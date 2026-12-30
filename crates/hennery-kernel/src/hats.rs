//! Hats (kernel spec §5; umbrella §8): the isolation boundary a session
//! belongs to. A hat is `{id, name, colour}`; every host has a default hat,
//! and per-host path rules (`prefix → hat`) pick another for the paths
//! under them. The registry keeps them beside the hosts, on the same
//! connection (`Hosts`), so a host and its default hat always change
//! together. Every query names the database's owner (kernel spec §1).
//!
//! Resolution (kernel spec §5.2) is a pure function of a host's rules, its
//! default hat and a canonical path (`resolve`): rules match by path
//! segment, the longest prefix wins, and no match means the host's default
//! hat. Canonicalisation itself happens on the host, where the filesystem
//! is; here a path is only ever checked to be in canonical form
//! (`is_canonical`), never trusted to be.

use crate::hosts::{Hosts, is_format_char, is_valid_display_field};
use crate::secret::random_bytes;
use anyhow::Result;
use hennery_proto::mcp_source::{McpSourceOverride, McpSourcePolicy, source_policy_for};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The colour a hat gets when none is given: slate, neither a warning nor
/// a brand.
pub const DEFAULT_COLOUR: &str = "#64748b";

/// The most path rules one host has (plan 5a decision 6).
pub const MAX_RULES: usize = 256;

/// The longest path accepted, in bytes: Linux's `PATH_MAX`.
pub const MAX_PATH: usize = 4096;

/// The schema component of the hats' host lists, beside the kernel's own
/// (`schema::COMPONENT`): a binary that does not know it leaves it be.
pub const HOSTS_COMPONENT: &str = "hat_hosts";

/// Its migrations: the hosts a hat may be used on (kernel spec §5.1). A hat
/// with no row may be used on every host. `Hosts` keeps every host's rules
/// and default hat within these rows.
pub const HOSTS_MIGRATIONS: &[&str] = &["
    CREATE TABLE hat_hosts (
        owner_id TEXT NOT NULL,
        hat_id TEXT NOT NULL,
        host_id TEXT NOT NULL,
        PRIMARY KEY (owner_id, hat_id, host_id),
        FOREIGN KEY (hat_id, owner_id) REFERENCES hats(id, owner_id) ON DELETE CASCADE,
        FOREIGN KEY (host_id, owner_id) REFERENCES hosts(id, owner_id) ON DELETE CASCADE);
"];

/// The `settings` key naming the hat a newly paired host gets (plan 5a
/// decision 2).
pub(crate) const DEFAULT_HAT_KEY: &str = "default_hat_id";

fn valid_source_patch(patch: Option<&BTreeMap<String, Option<McpSourcePolicy>>>) -> bool {
    patch.is_none_or(|patch| {
        patch.len() <= 128 && patch.keys().all(|agent| crate::session_defaults::valid_id(agent, 128))
    })
}

fn next_source_revision(previous: u64) -> Result<u64> {
    let next = previous
        .checked_add(1)
        .filter(|n| *n <= crate::session_defaults::MAX_REVISION as u64);
    next.ok_or_else(|| anyhow::anyhow!("MCP source revision exhausted"))
}

fn apply_source_patch(
    settings: &mut BTreeMap<String, McpSourceOverride>,
    fallback: McpSourcePolicy,
    fallback_revision: u64,
    patch: Option<&BTreeMap<String, Option<McpSourcePolicy>>>,
) -> Result<()> {
    for (agent, policy) in patch.into_iter().flatten() {
        if settings.get(agent).and_then(|setting| setting.policy) == *policy {
            continue;
        }
        let (_, previous) = source_policy_for(fallback, fallback_revision, settings, agent);
        settings.insert(
            agent.clone(),
            McpSourceOverride {
                policy: *policy,
                revision: next_source_revision(previous.max(fallback_revision))?,
            },
        );
    }
    Ok(())
}

/// One hat, as `GET /api/hats` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HatRecord {
    pub mcp_source_overrides: BTreeMap<String, McpSourceOverride>,
    pub mcp_source_policy: hennery_proto::mcp_source::McpSourcePolicy,
    pub mcp_policy_revision: u64,
    pub id: String,
    pub name: String,
    /// `#rrggbb`, lowercase.
    pub colour: String,
    pub created_at: i64,
    /// The hat newly paired hosts get as their default (kernel spec §4.1).
    pub default_for_new_hosts: bool,
    /// Its purge began and has not finished: it is frozen (plan 9c
    /// decision 10c, A12).
    pub purging: bool,
    /// Its logo's `ETag` (`logo::Logo::etag`), if it has a logo (plan
    /// 4d-B2). The bytes are read only by `Hosts::hat_logo`.
    pub logo: Option<String>,
    /// The hosts it may be used on, by id; `None`: every host.
    pub allowed_hosts: Option<Vec<String>>,
}

impl HatRecord {
    /// Whether a rule, a default or a session of `host_id` may name it.
    pub fn allows(&self, host_id: &str) -> bool {
        self.allowed_hosts
            .as_ref()
            .is_none_or(|hosts| hosts.iter().any(|id| id == host_id))
    }
}

/// One stored path rule of a host (kernel spec §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRule {
    pub id: String,
    /// Canonical: absolute, no `.` or `..`, no trailing slash.
    pub prefix: String,
    pub hat_id: String,
    /// The host resolved the prefix when the rule was saved. An unverified
    /// rule is stored as typed, normalised lexically (kernel spec §5.2).
    pub verified: bool,
}

/// A rule to store, its prefix already in canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRule {
    pub prefix: String,
    pub hat_id: String,
    pub verified: bool,
}

/// Which hat a path resolves to on a host, and the rule that decided it
/// (`None`: no rule matched, so the host's default hat).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub hat_id: String,
    pub rule_id: Option<String>,
}

/// The hat a session's canonical cwd gets (`Hosts::session_hat`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHat {
    Decided(Resolution),
    /// A rule would cover the path but for case, and would give another hat
    /// than what decided it (`near_miss`): the hat is in doubt, so the
    /// session does not start or resume.
    Ambiguous(PathRule),
}

/// The outcome of `Hosts::create_hat` and `Hosts::update_hat`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HatChange {
    Done(HatRecord),
    NotFound,
    /// Another hat of the owner has this name, in any case.
    NameTaken,
    /// The hat is frozen for its purge, and cannot become the default for
    /// new hosts (plan 9c A2); nothing changed.
    Purging,
    /// The hat is still used where the new host list would not allow it
    /// (where, and as what); nothing changed.
    InUse(String),
    /// The request is not acceptable (why); nothing changed.
    Invalid(String),
}

/// The outcome of `Hosts::begin_purge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeStart {
    /// The hat is frozen (now, or by a purge before): this many of its path
    /// rules went now.
    Frozen { rules: u64 },
    /// No such hat of the owner's, or its purge is done.
    NotFound,
    /// It is the hat new hosts get, or a host's default hat, a revoked
    /// host's included (plan 9c decision 10a, A2): nothing changed.
    IsDefault,
}

/// The outcome of `Hosts::replace_path_rules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesChange {
    /// The host's rules now, longest prefix first.
    Done(Vec<PathRule>),
    HostNotFound,
    /// A rule names this hat, which may not be used on the host; nothing
    /// changed.
    HatNotAllowed(String),
    Invalid(String),
    /// The set changed since the one the caller read (its `revision` is not
    /// the stored set's): nothing was written. Carries the set as stored.
    Changed(Vec<PathRule>),
}

/// The outcome of `Hosts::update_host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostChange {
    Done,
    NotFound,
    /// This hat may not be used on the host; nothing changed.
    HatNotAllowed(String),
    Invalid(String),
}

/// A hat's colour as given, if it is `#rrggbb`: returned lowercase. The
/// frontend applies it as a CSS custom property, so nothing else may pass.
pub fn parse_colour(input: &str) -> Option<String> {
    let hex = input.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("#{}", hex.to_ascii_lowercase()))
}

/// Why `name` cannot name a hat, if it cannot: the rule for host names (1
/// to 64 printable characters once trimmed, no invisible format characters).
pub fn hat_name_problem(name: &str) -> Option<String> {
    (!is_valid_display_field(name)).then(|| "a hat's name must be 1 to 64 printable characters".to_string())
}

/// `path` in canonical form by its text alone (kernel spec §5.2's
/// unverified rule): absolute, empty and `.` segments dropped, no trailing
/// slash. Refuses a relative path, a `..` segment (the review's O1: by its
/// text alone it can disagree with the filesystem when a parent is a
/// symlink), a NUL or other control character, and a path longer than
/// `MAX_PATH`. Symlinks are not resolved: only the host can do that.
pub fn normalize_lexically(path: &str) -> Result<String, String> {
    if !path.starts_with('/') {
        return Err("a path must be absolute".into());
    }
    if path.len() > MAX_PATH {
        return Err(format!("a path must be at most {MAX_PATH} bytes"));
    }
    if path.chars().any(char::is_control) {
        return Err("a path must not hold control characters".into());
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => return Err("a path must not hold `..`; give it as the host resolves it".into()),
            other => segments.push(other),
        }
    }
    Ok(format!("/{}", segments.join("/")))
}

/// Whether `path` is already in the form `normalize_lexically` gives. A
/// path from a host is checked with this before it is matched against any
/// rule: the host is authenticated, but its answer is still its own words.
pub fn is_canonical(path: &str) -> bool {
    normalize_lexically(path).is_ok_and(|normal| normal == path)
}

/// Whether the rule `prefix` covers `path`: it is the path, or a parent of
/// it by whole segments (`/p/acme` covers `/p/acme/x`, never
/// `/p/acme-infra`). Both are canonical.
///
/// The one segment rule, shared with the host's browse fence
/// (`hennery_proto::paths::is_within`, plan 6c's A9), so the fence and the
/// hat rules cannot disagree.
pub fn covers(prefix: &str, path: &str) -> bool {
    hennery_proto::paths::is_within(path, prefix)
}

/// The hat `path` (canonical) resolves to among a host's `rules`, with
/// `default_hat` when no rule covers it (kernel spec §5.2): the longest
/// covering prefix wins. Two rules never share a prefix on one host.
pub fn resolve(rules: &[PathRule], default_hat: &str, path: &str) -> Resolution {
    rules
        .iter()
        .filter(|rule| covers(&rule.prefix, path))
        .max_by_key(|rule| rule.prefix.len())
        .map(|rule| Resolution {
            hat_id: rule.hat_id.clone(),
            rule_id: Some(rule.id.clone()),
        })
        .unwrap_or_else(|| Resolution {
            hat_id: default_hat.to_string(),
            rule_id: None,
        })
}

/// A rule that does not cover `path` byte for byte but would if case were
/// ignored, that would then win over `decided` (a longer prefix than its
/// rule's, or any prefix when no rule decided), and that names another hat
/// (the review's P4). A case-insensitive volume is where that happens: the
/// rule's prefix holds another case than the directory has now, because it
/// was saved before the directory existed, or the directory was renamed
/// since (the review's B2, which is why verified rules count too). Its
/// sessions would fall silently to another hat (plan 5c decision 3).
pub fn near_miss<'a>(rules: &'a [PathRule], path: &str, decided: &Resolution) -> Option<&'a PathRule> {
    let decided_len = decided
        .rule_id
        .as_ref()
        .and_then(|id| rules.iter().find(|rule| &rule.id == id))
        .map_or(0, |rule| rule.prefix.len());
    let folded_path = path.to_lowercase();
    rules
        .iter()
        .filter(|rule| rule.prefix.len() > decided_len && rule.hat_id != decided.hat_id)
        .filter(|rule| !covers(&rule.prefix, path) && covers(&rule.prefix.to_lowercase(), &folded_path))
        .max_by_key(|rule| rule.prefix.len())
}

fn new_id(kind: &str) -> String {
    format!("{kind}-{}", hex::encode(random_bytes::<8>()))
}

fn read_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<PathRule> {
    Ok(PathRule {
        id: r.get(0)?,
        prefix: r.get(1)?,
        hat_id: r.get(2)?,
        verified: r.get(3)?,
    })
}

/// A host's rules, longest prefix first, inside the caller's lock.
pub(crate) fn rules_of(conn: &rusqlite::Connection, owner: &str, host_id: &str) -> Result<Vec<PathRule>> {
    let mut stmt = conn.prepare(
        "SELECT id, prefix, hat_id, verified FROM hat_path_rules
         WHERE host_id = ?1 AND owner_id = ?2 ORDER BY length(prefix) DESC, prefix",
    )?;
    let rows = stmt.query_map([host_id, owner], read_rule)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The revision of a host's set of rules: a digest of the set as stored,
/// so two reads of the same set agree, across restarts and rebuilds. A
/// client that read the set sends it back with its replacement; a set that
/// changed meanwhile is not overwritten (`RulesChange::Changed`).
pub fn rules_revision(rules: &[PathRule]) -> String {
    let mut hash = Sha256::new();
    for rule in rules {
        for field in [rule.id.as_str(), rule.prefix.as_str(), rule.hat_id.as_str()] {
            hash.update(field.as_bytes());
            hash.update([0]);
        }
        hash.update([u8::from(rule.verified), b'\n']);
    }
    hex::encode(&hash.finalize()[..16])
}

/// Whether `hat_id` is one of `owner`'s hats and not frozen for its purge:
/// a frozen hat is no hat for a rule or a host's default (plan 9c decision
/// 10c, A2).
fn hat_exists(conn: &rusqlite::Connection, owner: &str, hat_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM hats h WHERE h.id = ?1 AND h.owner_id = ?2
                 AND NOT EXISTS (SELECT 1 FROM purged_hats p WHERE p.hat_id = h.id AND p.owner_id = ?2)",
            [hat_id, owner],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether `owner`'s `hat_id` may be used on `host_id`: it has no host list,
/// or the host is on it.
pub fn hat_allowed_in(conn: &rusqlite::Connection, owner: &str, hat_id: &str, host_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM hat_hosts WHERE owner_id = ?1 AND hat_id = ?2)
             OR EXISTS (SELECT 1 FROM hat_hosts WHERE owner_id = ?1 AND hat_id = ?2 AND host_id = ?3)",
        [owner, hat_id, host_id],
        |r| r.get(0),
    )?)
}

/// Every host list of `owner`'s hats, by hat.
fn host_lists_of(conn: &rusqlite::Connection, owner: &str) -> Result<HashMap<String, Vec<String>>> {
    let mut stmt =
        conn.prepare("SELECT hat_id, host_id FROM hat_hosts WHERE owner_id = ?1 ORDER BY hat_id, host_id")?;
    let rows = stmt.query_map([owner], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut lists: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows {
        let (hat, host) = row?;
        lists.entry(hat).or_default().push(host);
    }
    Ok(lists)
}

/// Whether `owner` froze `hat_id` for its purge (plan 9c decision 10c): its
/// `purged_hats` row, which outlives the hat's (A7).
fn frozen(conn: &rusqlite::Connection, owner: &str, hat_id: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM purged_hats WHERE hat_id = ?1 AND owner_id = ?2",
            [hat_id, owner],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether `hat_id` is the hat `owner`'s new hosts get or the default hat of
/// any of their hosts, a revoked one's included: the hosts' foreign key
/// holds it either way (plan 9c decision 10a, A2).
fn is_default(conn: &rusqlite::Connection, owner: &str, hat_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM settings WHERE owner_id = ?2 AND key = ?3 AND value = ?1)
             OR EXISTS (SELECT 1 FROM hosts WHERE owner_id = ?2 AND default_hat_id = ?1)",
        params![hat_id, owner, DEFAULT_HAT_KEY],
        |r| r.get(0),
    )?)
}

fn hats_of(conn: &rusqlite::Connection, owner: &str) -> Result<Vec<HatRecord>> {
    let mut host_lists = host_lists_of(conn, owner)?;
    let mut stmt = conn.prepare(
        "SELECT h.id, h.name, h.colour, h.created_at, h.id = s.value,
                EXISTS (SELECT 1 FROM purged_hats p WHERE p.hat_id = h.id AND p.owner_id = ?1), h.logo_etag, h.mcp_source_policy, h.mcp_policy_revision, h.mcp_source_overrides
         FROM hats h
         LEFT JOIN settings s ON s.owner_id = h.owner_id AND s.key = ?2
         WHERE h.owner_id = ?1 ORDER BY h.created_at, h.id",
    )?;
    let rows = stmt.query_map([owner, DEFAULT_HAT_KEY], |r| {
        Ok(HatRecord {
            id: r.get(0)?,
            name: r.get(1)?,
            colour: r.get(2)?,
            created_at: r.get(3)?,
            default_for_new_hosts: r.get::<_, Option<bool>>(4)?.unwrap_or(false),
            purging: r.get(5)?,
            logo: r.get(6)?,
            mcp_source_policy: hennery_proto::mcp_source::McpSourcePolicy::parse(&r.get::<_, String>(7)?)
                .ok_or(rusqlite::Error::InvalidQuery)?,
            mcp_policy_revision: r.get::<_, i64>(8)? as u64,
            mcp_source_overrides: serde_json::from_str(&r.get::<_, String>(9)?)
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
            allowed_hosts: None,
        })
    })?;
    rows.map(|row| {
        let mut hat = row?;
        hat.allowed_hosts = host_lists.remove(&hat.id);
        Ok(hat)
    })
    .collect()
}

/// `owner`'s hat `hat_id`, inside the caller's lock or transaction.
pub(crate) fn hat_in(conn: &rusqlite::Connection, owner: &str, hat_id: &str) -> Result<Option<HatRecord>> {
    Ok(hats_of(conn, owner)?.into_iter().find(|hat| hat.id == hat_id))
}

/// Whether another of the owner's hats than `except` is named `name`,
/// ignoring case (plan 5a decision 4).
fn name_taken(hats: &[HatRecord], name: &str, except: Option<&str>) -> bool {
    let name = name.trim().to_lowercase();
    hats.iter()
        .any(|hat| Some(hat.id.as_str()) != except && hat.name.to_lowercase() == name)
}

impl Hosts {
    /// Every hat of the owner, oldest first.
    pub fn hats(&self) -> Result<Vec<HatRecord>> {
        hats_of(&self.conn(), self.owner_id())
    }

    pub fn hat(&self, hat_id: &str) -> Result<Option<HatRecord>> {
        Ok(self.hats()?.into_iter().find(|hat| hat.id == hat_id))
    }

    /// The hat newly paired hosts get as their default.
    pub fn default_hat_for_new_hosts(&self) -> Result<String> {
        Ok(self.conn().query_row(
            "SELECT value FROM settings WHERE owner_id = ?1 AND key = ?2",
            [self.owner_id(), DEFAULT_HAT_KEY],
            |r| r.get(0),
        )?)
    }

    /// A new hat, `colour` defaulting to `DEFAULT_COLOUR`.
    pub fn create_hat(&self, name: &str, colour: Option<&str>, now: i64) -> Result<HatChange> {
        self.create_hat_with_policy(name, colour, now, None)
    }

    pub fn create_hat_with_policy(
        &self,
        name: &str,
        colour: Option<&str>,
        now: i64,
        policy: Option<hennery_proto::mcp_source::McpSourcePolicy>,
    ) -> Result<HatChange> {
        self.create_hat_with_sources(name, colour, now, policy, None)
    }

    pub fn create_hat_with_sources(
        &self,
        name: &str,
        colour: Option<&str>,
        now: i64,
        policy: Option<McpSourcePolicy>,
        overrides: Option<&BTreeMap<String, Option<McpSourcePolicy>>>,
    ) -> Result<HatChange> {
        if !valid_source_patch(overrides) {
            return Ok(HatChange::Invalid(
                "invalid MCP source agent IDs or too many overrides".into(),
            ));
        }
        if let Some(problem) = hat_name_problem(name) {
            return Ok(HatChange::Invalid(problem));
        }
        let Some(colour) = parse_colour(colour.unwrap_or(DEFAULT_COLOUR)) else {
            return Ok(HatChange::Invalid("a hat's colour must be #rrggbb".into()));
        };
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if name_taken(&hats_of(&tx, self.owner_id())?, name, None) {
            return Ok(HatChange::NameTaken);
        }
        let id = new_id("hat");
        let mut settings = BTreeMap::new();
        apply_source_patch(&mut settings, policy.unwrap_or_default(), 0, overrides)?;
        tx.execute(
            "INSERT INTO hats(id, owner_id, name, colour, created_at, mcp_source_policy, mcp_source_overrides) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, self.owner_id(), name.trim(), colour, now, policy.unwrap_or_default().as_str(), serde_json::to_string(&settings)?],
        )?;
        let created = hats_of(&tx, self.owner_id())?.into_iter().find(|hat| hat.id == id);
        tx.commit()?;
        Ok(created.map_or(HatChange::NotFound, HatChange::Done))
    }

    /// Rename a hat, change its colour, or make it the one new hosts get.
    /// A hat stops being that default only by another taking its place, so
    /// `default_for_new_hosts` is `Some(true)` or absent.
    pub fn update_hat(
        &self,
        hat_id: &str,
        name: Option<&str>,
        colour: Option<&str>,
        default_for_new_hosts: Option<bool>,
    ) -> Result<HatChange> {
        self.update_hat_with_policy(hat_id, name, colour, default_for_new_hosts, None)
    }

    pub fn update_hat_with_policy(
        &self,
        hat_id: &str,
        name: Option<&str>,
        colour: Option<&str>,
        default_for_new_hosts: Option<bool>,
        policy: Option<hennery_proto::mcp_source::McpSourcePolicy>,
    ) -> Result<HatChange> {
        self.update_hat_with_sources(hat_id, name, colour, default_for_new_hosts, policy, None)
    }

    pub fn update_hat_with_sources(
        &self,
        hat_id: &str,
        name: Option<&str>,
        colour: Option<&str>,
        default_for_new_hosts: Option<bool>,
        policy: Option<McpSourcePolicy>,
        overrides: Option<&BTreeMap<String, Option<McpSourcePolicy>>>,
    ) -> Result<HatChange> {
        if !valid_source_patch(overrides) {
            return Ok(HatChange::Invalid(
                "invalid MCP source agent IDs or too many overrides".into(),
            ));
        }
        if let Some(problem) = name.and_then(hat_name_problem) {
            return Ok(HatChange::Invalid(problem));
        }
        let colour = match colour.map(parse_colour) {
            Some(None) => return Ok(HatChange::Invalid("a hat's colour must be #rrggbb".into())),
            Some(Some(colour)) => Some(colour),
            None => None,
        };
        if default_for_new_hosts == Some(false) {
            return Ok(HatChange::Invalid(
                "make another hat the default for new hosts instead".into(),
            ));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let hats = hats_of(&tx, self.owner_id())?;
        let Some(hat) = hats.iter().find(|hat| hat.id == hat_id) else {
            return Ok(HatChange::NotFound);
        };
        // Its name and colour still change; it is still listed (A12).
        if (default_for_new_hosts == Some(true) || policy.is_some() || overrides.is_some_and(|p| !p.is_empty()))
            && hat.purging
        {
            return Ok(HatChange::Purging);
        }
        // A host paired later is on no list, and would get this hat.
        if default_for_new_hosts == Some(true) && hat.allowed_hosts.is_some() {
            return Ok(HatChange::Invalid(
                "a hat limited to some hosts cannot be the default for new hosts: allow it on every host first".into(),
            ));
        }
        if let Some(name) = name {
            if name_taken(&hats, name, Some(hat_id)) {
                return Ok(HatChange::NameTaken);
            }
            tx.execute(
                "UPDATE hats SET name = ?2 WHERE id = ?1 AND owner_id = ?3",
                params![hat_id, name.trim(), self.owner_id()],
            )?;
        }
        if let Some(colour) = colour {
            tx.execute(
                "UPDATE hats SET colour = ?2 WHERE id = ?1 AND owner_id = ?3",
                params![hat_id, colour, self.owner_id()],
            )?;
        }
        if default_for_new_hosts == Some(true) {
            // Otherwise the transaction rolls back: the name and colour
            // changes above don't apply either.
            let moved = tx.execute(
                "UPDATE settings SET value = ?1 WHERE owner_id = ?2 AND key = ?3",
                params![hat_id, self.owner_id(), DEFAULT_HAT_KEY],
            )?;
            anyhow::ensure!(moved == 1, "the owner has no default hat setting to move");
        }
        let mut settings = hat.mcp_source_overrides.clone();
        let fallback = policy.unwrap_or(hat.mcp_source_policy);
        let fallback_revision = if fallback != hat.mcp_source_policy {
            next_source_revision(
                settings
                    .values()
                    .map(|s| s.revision)
                    .max()
                    .unwrap_or(0)
                    .max(hat.mcp_policy_revision),
            )?
        } else {
            hat.mcp_policy_revision
        };
        apply_source_patch(&mut settings, fallback, fallback_revision, overrides)?;
        if settings.len() > 128 {
            return Ok(HatChange::Invalid("too many MCP source overrides".into()));
        }
        if fallback != hat.mcp_source_policy || settings != hat.mcp_source_overrides {
            tx.execute(
                "UPDATE hats SET mcp_source_policy = ?3, mcp_policy_revision = ?4, mcp_source_overrides = ?5
                 WHERE owner_id = ?1 AND id = ?2",
                params![
                    self.owner_id(),
                    hat_id,
                    fallback.as_str(),
                    i64::try_from(fallback_revision)?,
                    serde_json::to_string(&settings)?
                ],
            )?;
        }
        let updated = hats_of(&tx, self.owner_id())?.into_iter().find(|hat| hat.id == hat_id);
        tx.commit()?;
        Ok(updated.map_or(HatChange::NotFound, HatChange::Done))
    }

    /// Limit a hat to `host_ids`, or with `None` allow it on every host.
    /// A list that leaves out a host whose default hat or path rule is this
    /// hat is refused, as is any list for the hat new hosts get. So no
    /// host's rules or default ever name a hat that is not allowed there,
    /// and what a path resolves to always is. Revoked hosts do not count:
    /// nothing starts on them.
    pub fn set_hat_hosts(&self, hat_id: &str, host_ids: Option<&[String]>) -> Result<HatChange> {
        let owner = self.owner_id();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(hat) = hat_in(&tx, owner, hat_id)? else {
            return Ok(HatChange::NotFound);
        };
        if hat.purging {
            return Ok(HatChange::Purging);
        }
        tx.execute(
            "DELETE FROM hat_hosts WHERE owner_id = ?1 AND hat_id = ?2",
            [owner, hat_id],
        )?;
        if let Some(host_ids) = host_ids {
            if host_ids.is_empty() {
                return Ok(HatChange::Invalid(
                    "choose at least one host, or allow every host".into(),
                ));
            }
            if hat.default_for_new_hosts {
                return Ok(HatChange::InUse(
                    "new hosts start with this hat: make another hat the default for new hosts first".into(),
                ));
            }
            for host_id in host_ids.iter().collect::<BTreeSet<_>>() {
                let added = tx.execute(
                    "INSERT INTO hat_hosts(owner_id, hat_id, host_id)
                     SELECT ?1, ?2, id FROM hosts WHERE owner_id = ?1 AND id = ?3 AND revoked_at IS NULL",
                    params![owner, hat_id, host_id],
                )?;
                if added == 0 {
                    return Ok(HatChange::Invalid(format!("no host {host_id:?}")));
                }
            }
            let uses = uses_outside_list(&tx, owner, hat_id)?;
            if !uses.is_empty() {
                return Ok(HatChange::InUse(format!(
                    "the hat is still used on hosts you left out, change that first: {}",
                    uses.join("; ")
                )));
            }
        }
        let updated = hat_in(&tx, owner, hat_id)?;
        tx.commit()?;
        Ok(updated.map_or(HatChange::NotFound, HatChange::Done))
    }

    /// A host's path rules, longest prefix first; `None` for an unknown
    /// host.
    pub fn path_rules(&self, host_id: &str) -> Result<Option<Vec<PathRule>>> {
        let conn = self.conn();
        if !host_exists(&conn, self.owner_id(), host_id)? {
            return Ok(None);
        }
        Ok(Some(rules_of(&conn, self.owner_id(), host_id)?))
    }

    /// The hats a new session on each host can get, by host id: the host's
    /// default hat and the hats its path rules name (`resolve`), without
    /// one frozen for its purge; oldest hat first. Revoked hosts are not in.
    /// Needs no look at the host lists: neither a default nor a rule names a
    /// hat not allowed on its host (`set_hat_hosts`).
    pub fn hats_by_host(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT h.id, t.id FROM hosts h
             JOIN hats t ON t.owner_id = h.owner_id
              AND (t.id = h.default_hat_id
                   OR EXISTS (SELECT 1 FROM hat_path_rules r
                              WHERE r.owner_id = h.owner_id AND r.host_id = h.id AND r.hat_id = t.id))
             WHERE h.owner_id = ?1 AND h.revoked_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM purged_hats p WHERE p.hat_id = t.id AND p.owner_id = ?1)
             ORDER BY h.id, t.created_at, t.id",
        )?;
        let rows = stmt.query_map([self.owner_id()], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
        let mut by_host: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in rows {
            let (host, hat) = row?;
            by_host.entry(host).or_default().push(hat);
        }
        Ok(by_host)
    }

    /// Replace a host's path rules with `rules`, in one transaction (kernel
    /// spec §8: the full set). Each prefix must already be canonical and
    /// each hat the owner's; no two rules share a prefix. `/` is refused:
    /// it is what the host's default hat is for (the review's O2). So is a
    /// prefix with an invisible format character, which could display as
    /// another path (O6). A rule whose prefix was there before keeps its id.
    pub fn replace_path_rules(&self, host_id: &str, rules: &[NewRule]) -> Result<RulesChange> {
        self.replace_path_rules_if(host_id, rules, None)
    }

    /// `replace_path_rules`, only if the stored set still has `expected` as
    /// its revision (`rules_revision`): the set the caller read is the one
    /// replaced, and a change made meanwhile is reported, not lost. `None`
    /// replaces whatever is there.
    pub fn replace_path_rules_if(
        &self,
        host_id: &str,
        rules: &[NewRule],
        expected: Option<&str>,
    ) -> Result<RulesChange> {
        if rules.len() > MAX_RULES {
            return Ok(RulesChange::Invalid(format!(
                "a host has at most {MAX_RULES} path rules"
            )));
        }
        let mut seen = BTreeSet::new();
        for rule in rules {
            if !is_canonical(&rule.prefix) {
                return Ok(RulesChange::Invalid(format!(
                    "{:?} is not an absolute path in canonical form",
                    rule.prefix
                )));
            }
            if rule.prefix == "/" {
                return Ok(RulesChange::Invalid(
                    "a rule for / is the host's default hat: change that instead".into(),
                ));
            }
            if rule.prefix.chars().any(is_format_char) {
                return Ok(RulesChange::Invalid(format!(
                    "{:?} holds an invisible format character",
                    rule.prefix
                )));
            }
            if !seen.insert(rule.prefix.as_str()) {
                return Ok(RulesChange::Invalid(format!("two rules for {:?}", rule.prefix)));
            }
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !host_exists(&tx, self.owner_id(), host_id)? {
            return Ok(RulesChange::HostNotFound);
        }
        for rule in rules {
            if !hat_exists(&tx, self.owner_id(), &rule.hat_id)? {
                return Ok(RulesChange::Invalid(format!("no hat {:?}", rule.hat_id)));
            }
            if !hat_allowed_in(&tx, self.owner_id(), &rule.hat_id, host_id)? {
                return Ok(RulesChange::HatNotAllowed(rule.hat_id.clone()));
            }
        }
        let current = rules_of(&tx, self.owner_id(), host_id)?;
        if let Some(expected) = expected
            && rules_revision(&current) != expected
        {
            return Ok(RulesChange::Changed(current));
        }
        let kept: HashMap<String, String> = current.into_iter().map(|rule| (rule.prefix, rule.id)).collect();
        tx.execute(
            "DELETE FROM hat_path_rules WHERE host_id = ?1 AND owner_id = ?2",
            [host_id, self.owner_id()],
        )?;
        for rule in rules {
            let id = kept.get(&rule.prefix).cloned().unwrap_or_else(|| new_id("rule"));
            tx.execute(
                "INSERT INTO hat_path_rules(id, owner_id, host_id, prefix, hat_id, verified)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, self.owner_id(), host_id, rule.prefix, rule.hat_id, rule.verified],
            )?;
        }
        let stored = rules_of(&tx, self.owner_id(), host_id)?;
        tx.commit()?;
        Ok(RulesChange::Done(stored))
    }

    /// The hat `path` resolves to on `host_id` (kernel spec §5.2), from
    /// one read of the host's default hat and its rules; `None` for an
    /// unknown host. `path` must be canonical: anything else is an error,
    /// never a guess.
    pub fn resolve_hat(&self, host_id: &str, path: &str) -> Result<Option<Resolution>> {
        anyhow::ensure!(is_canonical(path), "not a canonical path: {path:?}");
        let conn = self.conn();
        let Some(default_hat) = host_default_hat(&conn, self.owner_id(), host_id)? else {
            return Ok(None);
        };
        let rules = rules_of(&conn, self.owner_id(), host_id)?;
        Ok(Some(resolve(&rules, &default_hat, path)))
    }

    /// The hat a session whose canonical cwd is `path` gets on `host_id`
    /// (umbrella §8.2), unless a rule that misses only by case makes it
    /// ambiguous (`near_miss`); `None` for an unknown host. `path` must be
    /// canonical. The host's default hat and its rules are read in one
    /// transaction, so a rules change or a default change committed in
    /// between cannot mix the old one with the new (plan 5a's final review).
    pub fn session_hat(&self, host_id: &str, path: &str) -> Result<Option<SessionHat>> {
        anyhow::ensure!(is_canonical(path), "not a canonical path: {path:?}");
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let result = session_hat_in(&tx, self.owner_id(), host_id, path)?;
        tx.commit()?;
        Ok(result)
    }

    /// Whether one of the host's rules names a hat other than its default:
    /// rules only. This is half of whether the host is mixed (umbrella
    /// §8.5), which the gateway's fallback needs; the other half is a live
    /// session of another hat than the default (a default changed since it
    /// started), which only the sessions module knows (the review's A1).
    /// `false` for an unknown host.
    pub fn rules_name_other_hats(&self, host_id: &str) -> Result<bool> {
        let conn = self.conn();
        let Some(default_hat) = host_default_hat(&conn, self.owner_id(), host_id)? else {
            return Ok(false);
        };
        Ok(rules_of(&conn, self.owner_id(), host_id)?
            .iter()
            .any(|rule| rule.hat_id != default_hat))
    }

    /// Rename a host, or change its default hat (kernel spec §4.3), in one
    /// transaction. The hat must be the owner's.
    pub fn update_host(&self, host_id: &str, name: Option<&str>, default_hat_id: Option<&str>) -> Result<HostChange> {
        if let Some(name) = name
            && !is_valid_display_field(name)
        {
            return Ok(HostChange::Invalid(
                "a host's name must be 1 to 64 printable characters".into(),
            ));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !host_exists(&tx, self.owner_id(), host_id)? {
            return Ok(HostChange::NotFound);
        }
        if let Some(name) = name {
            tx.execute(
                "UPDATE hosts SET name = ?2 WHERE id = ?1 AND owner_id = ?3",
                params![host_id, name.trim(), self.owner_id()],
            )?;
        }
        if let Some(hat_id) = default_hat_id {
            if !hat_exists(&tx, self.owner_id(), hat_id)? {
                return Ok(HostChange::Invalid(format!("no hat {hat_id:?}")));
            }
            if !hat_allowed_in(&tx, self.owner_id(), hat_id, host_id)? {
                return Ok(HostChange::HatNotAllowed(hat_id.to_string()));
            }
            tx.execute(
                "UPDATE hosts SET default_hat_id = ?2 WHERE id = ?1 AND owner_id = ?3",
                params![host_id, hat_id, self.owner_id()],
            )?;
        }
        tx.commit()?;
        Ok(HostChange::Done)
    }

    /// Whether `hat_id` is the hat new hosts get or a host's default hat, a
    /// revoked host's included (plan 9c decision 10a): what a purge refuses.
    pub fn is_default_hat(&self, hat_id: &str) -> Result<bool> {
        is_default(&self.conn(), self.owner_id(), hat_id)
    }

    /// Whether a purge of `hat_id` began (plan 9c decision 10c): from then on
    /// nothing starts, resumes or moves in or out of it, and it is no hat for
    /// a rule or a host's default. Stays true once the purge is done (A7).
    pub fn is_frozen(&self, hat_id: &str) -> Result<bool> {
        frozen(&self.conn(), self.owner_id(), hat_id)
    }

    /// Freeze `hat_id` for its purge (kernel spec §5.5; plan 9c decision
    /// 10c), in one transaction that re-checks it is no default (A2):
    /// record it in `purged_hats`, unless a purge before did, and delete
    /// every rule that names it, on every host. Again on a frozen hat it
    /// freezes again, and takes any rule that names it, so a purge that
    /// stopped resumes from here.
    pub fn begin_purge(&self, hat_id: &str, now: i64) -> Result<PurgeStart> {
        let owner = self.owner_id();
        let mut conn = self.conn();
        // Immediate: what is read here must still hold at the commit, and a
        // writer on another connection (the sessions store) waits for it.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !hats_of(&tx, owner)?.iter().any(|hat| hat.id == hat_id) {
            return Ok(PurgeStart::NotFound);
        }
        if is_default(&tx, owner, hat_id)? {
            return Ok(PurgeStart::IsDefault);
        }
        tx.execute(
            "INSERT INTO purged_hats(hat_id, owner_id, purged_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(hat_id) DO NOTHING",
            params![hat_id, owner, now],
        )?;
        // Hat ids are unique across owners, so a row of another owner's for
        // this id is no freeze of this hat.
        anyhow::ensure!(
            frozen(&tx, owner, hat_id)?,
            "another owner's purged_hats row names {hat_id}"
        );
        let rules = tx.execute(
            "DELETE FROM hat_path_rules WHERE hat_id = ?1 AND owner_id = ?2",
            [hat_id, owner],
        )?;
        tx.commit()?;
        Ok(PurgeStart::Frozen { rules: rules as u64 })
    }

    /// The last step of `hat_id`'s purge (plan 9c decision 10e): delete the
    /// hat's row, only while it is frozen; its project recents go with it
    /// (`ON DELETE CASCADE`). Its `purged_hats` row stays (A7). `false` if
    /// there was no frozen hat to delete. Whatever still references the hat
    /// (a rule, a host's default, a module's row) fails it, by its foreign
    /// key: the hooks ran first.
    pub fn finish_purge(&self, hat_id: &str) -> Result<bool> {
        let deleted = self.conn().execute(
            "DELETE FROM hats WHERE id = ?1 AND owner_id = ?2
                 AND EXISTS (SELECT 1 FROM purged_hats p WHERE p.hat_id = hats.id AND p.owner_id = ?2)",
            [hat_id, self.owner_id()],
        )?;
        Ok(deleted == 1)
    }

    /// Every hat the owner purged or is purging, the oldest purge first:
    /// what `forget_hat` tells a host after its handshake (plan 9c decision
    /// 12, A7).
    pub fn purged_hats(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT hat_id FROM purged_hats WHERE owner_id = ?1 ORDER BY purged_at, hat_id")?;
        let rows = stmt.query_map([self.owner_id()], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How many path rules name `hat_id`, and how many project recents it
    /// has, on every host: what a purge would delete of the kernel's (plan
    /// 9c decision 11).
    pub fn purge_counts(&self, hat_id: &str) -> Result<(u64, u64)> {
        Ok(self.conn().query_row(
            "SELECT (SELECT count(*) FROM hat_path_rules WHERE hat_id = ?1 AND owner_id = ?2),
                    (SELECT count(*) FROM project_recents WHERE hat_id = ?1 AND owner_id = ?2)",
            [hat_id, self.owner_id()],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?)
    }
}

/// Resolve placement under the caller's coordinated database gate, including
/// mutation transactions. Allocation, dispatch and external host handoff use
/// this rather than retaining a preflight path-rule decision.
pub fn session_hat_in(
    conn: &rusqlite::Connection,
    owner: &str,
    host_id: &str,
    path: &str,
) -> Result<Option<SessionHat>> {
    anyhow::ensure!(is_canonical(path), "not a canonical path");
    let Some(default_hat) = host_default_hat(conn, owner, host_id)? else {
        return Ok(None);
    };
    let rules = rules_of(conn, owner, host_id)?;
    let decided = resolve(&rules, &default_hat, path);
    Ok(Some(match near_miss(&rules, path, &decided) {
        Some(rule) => SessionHat::Ambiguous(rule.clone()),
        None => SessionHat::Decided(decided),
    }))
}

/// Where `hat_id` is a host's default hat or in its rules though its host
/// list leaves that host out, in words, one entry per host and use.
fn uses_outside_list(conn: &rusqlite::Connection, owner: &str, hat_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT h.name, h.default_hat_id = ?2,
                (SELECT count(*) FROM hat_path_rules r WHERE r.host_id = h.id AND r.owner_id = ?1 AND r.hat_id = ?2)
         FROM hosts h
         WHERE h.owner_id = ?1 AND h.revoked_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM hat_hosts a WHERE a.owner_id = ?1 AND a.hat_id = ?2 AND a.host_id = h.id)
         ORDER BY h.name, h.id",
    )?;
    let rows = stmt.query_map([owner, hat_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut uses = Vec::new();
    for row in rows {
        let (host, default, rules) = row?;
        if default {
            uses.push(format!("the default hat on {host}"));
        }
        match rules {
            0 => {}
            1 => uses.push(format!("1 folder on {host}")),
            n => uses.push(format!("{n} folders on {host}")),
        }
    }
    Ok(uses)
}

fn host_exists(conn: &rusqlite::Connection, owner: &str, host_id: &str) -> Result<bool> {
    Ok(host_default_hat(conn, owner, host_id)?.is_some())
}

pub(crate) fn host_default_hat(conn: &rusqlite::Connection, owner: &str, host_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT default_hat_id FROM hosts WHERE id = ?1 AND owner_id = ?2",
            [host_id, owner],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_source_overrides_have_independent_revisions_and_monotonic_reset() {
        use McpSourcePolicy::{Legacy, ManagedOnly, ManagedPlusNative};
        let hosts = Hosts::open_in_memory().unwrap();
        let patch = BTreeMap::from([("claude".into(), Some(ManagedOnly)), ("codex".into(), Some(Legacy))]);
        let HatChange::Done(hat) = hosts
            .create_hat_with_sources("Work", None, 1, None, Some(&patch))
            .unwrap()
        else {
            panic!("created")
        };
        let select = |hat: &HatRecord, agent: &str| {
            source_policy_for(
                hat.mcp_source_policy,
                hat.mcp_policy_revision,
                &hat.mcp_source_overrides,
                agent,
            )
        };
        assert_eq!(select(&hat, "claude"), (ManagedOnly, 1));
        assert_eq!(select(&hat, "codex"), (Legacy, 1));
        assert_eq!(select(&hat, "unknown"), (Legacy, 0));
        let edit = |agent: &str, policy| {
            hosts
                .update_hat_with_sources(
                    &hat.id,
                    None,
                    None,
                    None,
                    None,
                    Some(&BTreeMap::from([(agent.into(), policy)])),
                )
                .unwrap()
        };
        let HatChange::Done(changed) = edit("claude", Some(ManagedPlusNative)) else {
            panic!("edited")
        };
        assert_eq!(select(&changed, "claude"), (ManagedPlusNative, 2));
        assert_eq!(select(&changed, "codex"), (Legacy, 1));
        let HatChange::Done(unchanged) = edit("claude", Some(ManagedPlusNative)) else {
            panic!("no-op")
        };
        assert_eq!(changed, unchanged);
        let HatChange::Done(fallback) = hosts
            .update_hat_with_policy(&hat.id, None, None, None, Some(ManagedOnly))
            .unwrap()
        else {
            panic!("fallback")
        };
        assert_eq!(select(&fallback, "claude"), (ManagedPlusNative, 2));
        assert_eq!(select(&fallback, "codex"), (Legacy, 1));
        let HatChange::Done(reset) = edit("codex", None) else {
            panic!("reset")
        };
        let (policy, revision) = select(&reset, "codex");
        assert_eq!(policy, ManagedOnly);
        assert!(revision > fallback.mcp_policy_revision);
        assert_eq!(reset.mcp_source_overrides["codex"].policy, None);
        let HatChange::Done(noop_reset) = edit("codex", None) else {
            panic!("reset no-op")
        };
        assert_eq!(reset, noop_reset);
        let HatChange::Done(legacy) = edit("codex", Some(Legacy)) else {
            panic!("explicit defaults")
        };
        assert_eq!(select(&legacy, "codex"), (Legacy, revision + 1));
        assert_eq!(select(&legacy, "claude"), (ManagedPlusNative, 2));
    }

    #[test]
    fn agent_source_overrides_preserve_owner_purge_and_invalid_id_guards() {
        let hosts = Hosts::open_in_memory().unwrap();
        let HatChange::Done(hat) = hosts.create_hat("Work", None, 1).unwrap() else {
            panic!("created")
        };
        let patch = BTreeMap::from([("claude".into(), Some(McpSourcePolicy::ManagedOnly))]);
        hosts.conn().execute_batch("INSERT INTO owners(id,created_at) VALUES ('foreign',1); INSERT INTO hats(id,owner_id,name,colour,created_at) VALUES ('foreign-hat','foreign','Foreign','#000000',1);").unwrap();
        assert!(matches!(
            hosts
                .update_hat_with_sources("foreign-hat", None, None, None, None, Some(&patch))
                .unwrap(),
            HatChange::NotFound
        ));
        assert!(hosts.hat("foreign-hat").unwrap().is_none());
        for id in ["", "invalid\nagent"] {
            assert!(matches!(
                hosts
                    .update_hat_with_sources(
                        &hat.id,
                        None,
                        None,
                        None,
                        None,
                        Some(&BTreeMap::from([(id.into(), Some(McpSourcePolicy::Legacy))]))
                    )
                    .unwrap(),
                HatChange::Invalid(_)
            ));
        }
        let oversized = (0..129)
            .map(|n| (format!("agent-{n}"), Some(McpSourcePolicy::Legacy)))
            .collect();
        assert!(matches!(
            hosts
                .update_hat_with_sources(&hat.id, None, None, None, None, Some(&oversized))
                .unwrap(),
            HatChange::Invalid(_)
        ));
        assert!(matches!(
            hosts.begin_purge(&hat.id, 2).unwrap(),
            PurgeStart::Frozen { .. }
        ));
        assert!(matches!(
            hosts
                .update_hat_with_sources(&hat.id, None, None, None, None, Some(&patch))
                .unwrap(),
            HatChange::Purging
        ));
        assert!(hosts.hat(&hat.id).unwrap().unwrap().mcp_source_overrides.is_empty());
    }

    fn rule(id: &str, prefix: &str, hat: &str) -> PathRule {
        PathRule {
            id: id.into(),
            prefix: prefix.into(),
            hat_id: hat.into(),
            verified: true,
        }
    }

    /// Kernel spec §11: segment match, longest prefix, default fallback.
    #[test]
    fn resolution_matches_whole_segments_and_the_longest_prefix_wins() {
        let rules = [
            rule("r-acme", "/p/acme", "hat-acme"),
            rule("r-secret", "/p/acme/secret", "hat-secret"),
            rule("r-root", "/srv", "hat-srv"),
        ];
        let cases = [
            ("/p/acme", "hat-acme", Some("r-acme")),
            ("/p/acme/x", "hat-acme", Some("r-acme")),
            ("/p/acme-infra", "hat-default", None),
            ("/p/acme-infra/x", "hat-default", None),
            ("/p/acme/secret", "hat-secret", Some("r-secret")),
            ("/p/acme/secret/deep/er", "hat-secret", Some("r-secret")),
            ("/p/acme/secretive", "hat-acme", Some("r-acme")),
            ("/p", "hat-default", None),
            ("/", "hat-default", None),
            ("/srv/x", "hat-srv", Some("r-root")),
        ];
        for (path, hat, rule_id) in cases {
            let got = resolve(&rules, "hat-default", path);
            assert_eq!((got.hat_id.as_str(), got.rule_id.as_deref()), (hat, rule_id), "{path}");
        }
        // The order the rules come in does not matter.
        let mut reversed = rules.clone();
        reversed.reverse();
        assert_eq!(
            resolve(&reversed, "hat-default", "/p/acme/secret/x").hat_id,
            "hat-secret"
        );
    }

    /// Plan 5c decision 3: a rule that misses only by case, would win, and
    /// names another hat is a near miss, verified or not (the review's B2:
    /// a directory renamed since the rule was saved); a shorter one, one
    /// that matches anyway, or one of the deciding hat (P4) is not.
    #[test]
    fn a_near_miss_is_a_rule_that_misses_only_by_case() {
        let rules = [
            PathRule {
                verified: false,
                ..rule("r-acme", "/Users/me/acme", "hat-x")
            },
            rule("r-users", "/Users/me", "hat-me"),
            rule("r-renamed", "/Users/me/Other", "hat-o"),
            rule("r-same", "/Users/me/Same", "hat-me"),
            rule("r-short", "/users", "hat-x"),
        ];
        let decided = |path: &str| resolve(&rules, "d", path);
        let miss = |path: &str| near_miss(&rules, path, &decided(path)).map(|r| r.id.clone());
        assert_eq!(miss("/Users/me/Acme/x").as_deref(), Some("r-acme"));
        assert_eq!(miss("/Users/me/acme/x"), None, "it matches as it is");
        assert_eq!(miss("/Users/me/other").as_deref(), Some("r-renamed"));
        assert_eq!(miss("/Users/me/same"), None, "the same hat decides anyway");
        // `/users` is shorter than `/Users/me`, which decided: no doubt.
        assert_eq!(miss("/Users/me/x"), None);
        assert_eq!(miss("/USERS/x").as_deref(), Some("r-short"));
    }

    #[test]
    fn a_rule_for_the_root_covers_every_path() {
        let rules = [rule("r", "/", "hat-root"), rule("r-p", "/p", "hat-p")];
        assert_eq!(resolve(&rules, "d", "/x").hat_id, "hat-root");
        assert_eq!(resolve(&rules, "d", "/").hat_id, "hat-root");
        assert_eq!(resolve(&rules, "d", "/p/x").hat_id, "hat-p");
        assert_eq!(resolve(&rules, "d", "/pq").hat_id, "hat-root");
    }

    /// The review's O1: a `..` is refused, never applied by its text.
    #[test]
    fn lexical_normalisation_drops_dots_and_slashes_and_refuses_what_is_not_a_path() {
        let cases = [
            ("/", "/"),
            ("//", "/"),
            ("/p/acme/", "/p/acme"),
            ("/p//acme", "/p/acme"),
            ("/p/./acme", "/p/acme"),
            ("/p/acme/...", "/p/acme/..."),
            ("/p/..acme", "/p/..acme"),
            ("/p/ac me", "/p/ac me"),
        ];
        for (input, normal) in cases {
            assert_eq!(normalize_lexically(input).as_deref(), Ok(normal), "{input:?}");
        }
        for bad in [
            "",
            "p/acme",
            "~/p",
            "./p",
            "/p/\0x",
            "/p/\nx",
            "/p/x/../acme",
            "/../p",
            "/p/acme/..",
        ] {
            assert!(normalize_lexically(bad).is_err(), "{bad:?}");
        }
        assert!(normalize_lexically(&format!("/{}", "a".repeat(MAX_PATH))).is_err());
        assert!(normalize_lexically(&format!("/{}", "a".repeat(MAX_PATH - 1))).is_ok());
    }

    #[test]
    fn only_a_path_in_canonical_form_is_canonical() {
        for good in ["/", "/p", "/p/acme", "/p/acme/..."] {
            assert!(is_canonical(good), "{good:?}");
        }
        for bad in ["", "p", "/p/", "//p", "/p/./x", "/p/../x", "/p/..", "/p\0"] {
            assert!(!is_canonical(bad), "{bad:?}");
        }
    }

    /// Plan 5a decision 3: a database as 3c left it gets one default hat
    /// per owner, named in `settings`, and every host keeps everything it
    /// had and gains that hat as its default.
    #[test]
    fn the_migration_gives_every_host_its_owners_default_hat() {
        use crate::schema::{COMPONENT, MIGRATIONS};
        let mut conn = crate::db::open_in_memory().unwrap();
        crate::db::migrate_component(&mut conn, COMPONENT, &MIGRATIONS[..5]).unwrap();
        let owner: String = conn.query_row("SELECT id FROM owners", [], |r| r.get(0)).unwrap();
        conn.execute(
            "INSERT INTO hosts(id, owner_id, name, public_key, platform, host_version, capabilities, created_at,
                               last_seen_at, revoked_at)
             VALUES ('host-old', ?1, 'laptop', 'aa', 'linux', '0.0.0', '[\"park\"]', 1, 2, 3)",
            [&owner],
        )
        .unwrap();
        crate::db::migrate_component(&mut conn, COMPONENT, MIGRATIONS).unwrap();

        let hats: Vec<(String, String, String)> = conn
            .prepare("SELECT id, owner_id, name FROM hats")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(hats.len(), 1, "{hats:?}");
        let (hat, hat_owner, name) = &hats[0];
        assert_eq!((hat_owner.as_str(), name.as_str()), (owner.as_str(), "Personal"));
        let default: String = conn
            .query_row(
                "SELECT value FROM settings WHERE owner_id = ?1 AND key = 'default_hat_id'",
                [&owner],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(&default, hat);
        let host: (String, String, String, String, i64, i64, i64) = conn
            .query_row(
                "SELECT owner_id, public_key, capabilities, default_hat_id, created_at, last_seen_at, revoked_at
                 FROM hosts WHERE id = 'host-old'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(host, (owner, "aa".into(), "[\"park\"]".into(), hat.clone(), 1, 2, 3));
        // The rebuilt table keeps its constraints: a default hat that is
        // not a hat is refused.
        assert!(
            conn.execute("UPDATE hosts SET default_hat_id = 'hat-nope' WHERE id = 'host-old'", [])
                .is_err()
        );
    }

    /// The review's A3: a host's default hat, and a rule's host and hat,
    /// are the owner's own, by the schema itself, whatever a statement
    /// forgets. The colour and the verified flag are checked there too
    /// (O4).
    #[test]
    fn the_schema_keeps_hosts_hats_and_rules_within_one_owner() {
        let mut conn = crate::db::open_in_memory().unwrap();
        let owner = crate::db::kernel_owner(&mut conn).unwrap();
        let mine: String = conn.query_row("SELECT id FROM hats", [], |r| r.get(0)).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO owners(id, created_at) VALUES ('owner-other', 1);
             INSERT INTO hats(id, owner_id, name, colour, created_at) VALUES ('hat-other', 'owner-other', 'x', '#000000', 1);
             INSERT INTO hosts(id, owner_id, name, public_key, platform, host_version, default_hat_id, created_at)
                 VALUES ('host-1', '{owner}', 'laptop', 'aa', 'linux', '0.0.0', '{mine}', 1);"
        ))
        .unwrap();
        let refused = [
            "UPDATE hosts SET default_hat_id = 'hat-other' WHERE id = 'host-1'".to_string(),
            format!(
                "INSERT INTO hosts(id, owner_id, name, public_key, platform, host_version, default_hat_id, created_at)
                 VALUES ('host-2', '{owner}', 'laptop', 'bb', 'linux', '0.0.0', 'hat-other', 1)"
            ),
            format!(
                "INSERT INTO hat_path_rules(id, owner_id, host_id, prefix, hat_id, verified)
                 VALUES ('rule-1', '{owner}', 'host-1', '/p', 'hat-other', 1)"
            ),
            "INSERT INTO hat_path_rules(id, owner_id, host_id, prefix, hat_id, verified)
             VALUES ('rule-2', 'owner-other', 'host-1', '/p', 'hat-other', 1)"
                .to_string(),
            format!("UPDATE hats SET colour = 'red' WHERE id = '{mine}'"),
            format!("UPDATE hats SET colour = '#ABCDEF' WHERE id = '{mine}'"),
            format!(
                "INSERT INTO hat_path_rules(id, owner_id, host_id, prefix, hat_id, verified)
                 VALUES ('rule-3', '{owner}', 'host-1', '/p', '{mine}', 2)"
            ),
        ];
        for sql in &refused {
            assert!(conn.execute(sql, []).is_err(), "{sql}");
        }
        // The control: the same rule, all the owner's, is stored.
        conn.execute(
            &format!(
                "INSERT INTO hat_path_rules(id, owner_id, host_id, prefix, hat_id, verified)
                 VALUES ('rule-4', '{owner}', 'host-1', '/p', '{mine}', 1)"
            ),
            [],
        )
        .unwrap();
    }

    #[test]
    fn a_colour_is_six_hex_digits_and_comes_back_lowercase() {
        assert_eq!(parse_colour("#A1b2C3").as_deref(), Some("#a1b2c3"));
        for bad in ["a1b2c3", "#a1b2c", "#a1b2c3d", "#g1b2c3", "red", "#a1b2c3;x", ""] {
            assert_eq!(parse_colour(bad), None, "{bad:?}");
        }
    }
}
