//! A delivery is a versioned completion record. Its availability can change without reopening work.
use super::{Criterion, Ticket, UpdateTicket};
use crate::{attachments, store::Store};
use anyhow::{Result, ensure};
use axum::http::Uri;
use hennery_kernel::egress::Url;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read};

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Reported {
    Available,
    Unavailable,
    Lost,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultCheck {
    pub state: Reported,
    #[serde(default)]
    pub expires_at: Option<i64>,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delivery {
    pub version: i64,
    pub at: i64,
    pub actor: String,
    pub result: String,
    pub criteria: Vec<Criterion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<ResultObservation>,
    pub check: Option<ResultCheck>,
}

impl Delivery {
    /// A summary can attest to the recorded proof, never to current artifact
    /// availability. The result panel performs that separate access check.
    pub(crate) fn recorded_for(&self, ticket: &Ticket, now: i64) -> bool {
        self.result == ticket.result
            && self.criteria == ticket.criteria
            && !self.result.trim().is_empty()
            && self.check.as_ref().is_none_or(|check| {
                matches!(check.state, Reported::Available) && check.expires_at.is_none_or(|at| at > now)
            })
            && self.targets.iter().all(|target| match reference(target) {
                Reference::External(url) => self.check.is_some() || self.observations.iter().any(|o| o.url == url),
                Reference::Artifact { .. } | Reference::Local => false,
                Reference::Text => true,
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResultObservation {
    pub url: String,
    pub at: i64,
    pub revision: String,
    pub detail: String,
}

enum Reference<'a> {
    Text,
    External(&'a str),
    Artifact {
        session: String,
        artifact: String,
        revision: u32,
    },
    Local,
}

fn local_file(raw: &str) -> bool {
    let path = raw.trim_matches('\u{60}');
    if path.starts_with('/')
        || path.starts_with("~/")
        || path.starts_with("./")
        || path.starts_with("../")
        || path.starts_with(r"\\")
        || path.as_bytes().get(1..3) == Some(b":\\")
        || (!path.contains(char::is_whitespace) && path.contains('\\'))
        || path.starts_with("file:")
    {
        return true;
    }
    if path.contains(char::is_whitespace) {
        return false;
    }
    let basename = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, ext)) = basename.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || ext.is_empty() {
        return false;
    }
    // An extension plus a directory makes a relative file path explicit. A bare
    // word with a dot can be normal text, e.g. a release number or a domain name.
    const OUTPUT_EXTENSIONS: &str = "pdf doc docx odt txt md rtf csv xls xlsx ods ppt pptx odp zip tar gz tgz json yaml yml html png jpg jpeg gif svg webp mp3 mp4 wav";
    path.contains('/')
        || OUTPUT_EXTENSIONS
            .split_whitespace()
            .any(|known| known.eq_ignore_ascii_case(ext))
}

fn reference(raw: &str) -> Reference<'_> {
    let raw = raw.trim();
    if let Ok(uri) = raw.parse::<Uri>() {
        let segments: Vec<_> = uri.path().split('/').collect();
        if raw.starts_with("/api/sessions/")
            && let ["", "api", "sessions", session, "artifacts", artifact, rev] = segments.as_slice()
        {
            if uri.query().is_none()
                && [session, artifact]
                    .iter()
                    .all(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')))
                && let Ok(revision) = rev.parse::<u32>()
                && revision > 0
            {
                return Reference::Artifact {
                    session: session.to_string(),
                    artifact: artifact.to_string(),
                    revision,
                };
            }
            return Reference::Local;
        }
    }
    if let Ok(url) = Url::parse(raw)
        && matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
    {
        return Reference::External(raw);
    }
    if local_file(raw) || (!raw.contains(char::is_whitespace) && raw.contains("://")) {
        Reference::Local
    } else {
        Reference::Text
    }
}

// Preserve original text in the completion snapshot. A native reference is pinned to a
// relative revision path while the collector's public origin is known and authorized.
fn delivery_targets(result: &str, origin: Option<&str>) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = result.trim();
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let Some(at) = ["https://", "http://", "/api/sessions/"]
            .iter()
            .filter_map(|prefix| lower.find(prefix))
            .min()
        else {
            break;
        };
        let start = &rest[at..];
        let end = start
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '\u{60}' | '[' | ']'))
            .unwrap_or(start.len());
        let boundary = rest[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '<' | '"' | '\'' | '\u{60}' | '['));
        if !boundary {
            rest = &start[end..];
            continue;
        }
        let mut token = start[..end].trim_end_matches([',', ';']);
        if result.trim() != token {
            token = token.trim_end_matches('.');
            while token.ends_with(')') && token.matches(')').count() > token.matches('(').count() {
                token = &token[..token.len() - 1];
            }
        }
        let mut target = token.to_owned();
        if let Ok(url) = Url::parse(token)
            && origin == Some(url.origin().ascii_serialization().as_str())
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && matches!(reference(url.path()), Reference::Artifact { .. })
        {
            target = url.path().to_owned();
        }
        if !targets.contains(&target) {
            targets.push(target);
        }
        rest = &start[end..];
    }
    // Relative Markdown destinations refer to files on the originating host.
    // In-document anchors refer to text already delivered on the ticket itself.
    for link in result.split("](").skip(1) {
        let Some((destination, _)) = link.split_once(')') else {
            continue;
        };
        let destination = destination.trim();
        let target = if let Some(inner) = destination.strip_prefix('<') {
            inner.split('>').next().unwrap_or(inner)
        } else {
            destination.split_whitespace().next().unwrap_or_default()
        };
        if !target.is_empty()
            && !target.starts_with('#')
            && !matches!(reference(target), Reference::External(_) | Reference::Artifact { .. })
            && !targets.iter().any(|t| t == target)
        {
            targets.push(target.to_owned());
        }
    }
    targets
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Observed,
    Confirmed,
    Unverified,
    Unavailable,
    Lost,
    Expired,
}

#[derive(Serialize)]
pub struct ResultView {
    #[serde(flatten)]
    delivery: Delivery,
    kind: &'static str,
    availability: Availability,
    href: Option<String>,
    links: Vec<ResultLink>,
}
#[derive(Serialize)]
pub struct ResultLink {
    kind: &'static str,
    availability: Availability,
    href: Option<String>,
}

#[derive(Serialize)]
pub struct ResultPage {
    pub results: Vec<ResultView>,
    pub next_before: Option<i64>,
}

impl Store {
    fn artifact_availability(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        session: &str,
        artifact: &str,
        revision: u32,
        verify_bytes: bool,
    ) -> Result<Availability> {
        // Match the native download's session lifecycle and immutable revision, additionally
        // restricting the lookup to the ticket hat. Do not query another hat for recovery.
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT r.sha256,r.size FROM sessions s JOIN artifact_revisions r
              ON r.owner_id = ?1 AND r.session_id=s.id
             JOIN attachments a ON a.owner_id = ?1 AND a.sha256=r.sha256
             WHERE s.owner_id = ?1 AND s.hat_id=?2 AND s.id=?3 AND s.lifecycle<>'deleted'
               AND r.artifact_id=?4 AND r.revision=?5",
                params![self.owner_id(), hat, session, artifact, revision],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((hash, size)) = row else {
            let removed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE owner_id = ?1 AND hat_id=?2 AND id=?3 AND lifecycle='deleted')",params![self.owner_id(),hat,session],|r|r.get(0))?;
            return Ok(if removed {
                Availability::Lost
            } else {
                Availability::Unavailable
            });
        };
        let Some(dir) = self.attachments.as_deref() else {
            return Ok(Availability::Unavailable);
        };
        ensure!(attachments::is_sha256(&hash), "invalid_artifact_hash");
        let path = dir.join(&hash);
        let file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Availability::Lost),
            Err(_) => return Ok(Availability::Unavailable),
        };
        let Ok(meta) = file.metadata() else {
            return Ok(Availability::Unavailable);
        };
        if !meta.is_file() || Some(meta.len()) != u64::try_from(size).ok() {
            return Ok(Availability::Lost);
        }
        // Content-addressed blobs never change in place. Check the digest at acceptance;
        // later availability reads only need the indexed revision and a readable file.
        if verify_bytes {
            let mut bytes = Vec::new();
            if file.take(meta.len() + 1).read_to_end(&mut bytes).is_err() {
                return Ok(Availability::Unavailable);
            }
            if hennery_kernel::secret::sha256_hex(&bytes) != hash {
                return Ok(Availability::Lost);
            }
        }
        Ok(Availability::Available)
    }

    fn result_view(
        &self,
        tx: &Transaction<'_>,
        hat: &str,
        d: Delivery,
        now: i64,
        verify_bytes: bool,
    ) -> Result<ResultView> {
        let mut links = Vec::new();
        for target in &d.targets {
            let (kind, availability, href) = match reference(target) {
                Reference::Artifact {
                    session,
                    artifact,
                    revision,
                } => {
                    let status = self.artifact_availability(tx, hat, &session, &artifact, revision, verify_bytes)?;
                    (
                        "artifact",
                        status,
                        (status == Availability::Available)
                            .then(|| format!("/api/sessions/{session}/artifacts/{artifact}/{revision}")),
                    )
                }
                Reference::External(url) => {
                    let status = match d.check.as_ref().map(|c| &c.state) {
                        Some(Reported::Available) => Availability::Confirmed,
                        Some(Reported::Unavailable) => Availability::Unavailable,
                        Some(Reported::Lost) => Availability::Lost,
                        None if d.observations.iter().any(|o| o.url == url) => Availability::Observed,
                        None => Availability::Unverified,
                    };
                    ("external", status, Some(url.to_owned()))
                }
                _ => ("local_path", Availability::Unavailable, None),
            };
            links.push(ResultLink {
                kind,
                availability,
                href,
            });
        }
        let (kind, mut availability) = match links.as_slice() {
            [] if matches!(reference(&d.result), Reference::Local) => ("local_path", Availability::Unavailable),
            [] => ("text", Availability::Available),
            [one] => (one.kind, one.availability),
            _ => (
                "bundle",
                links.iter().map(|l| l.availability).max().expect("nonempty links"),
            ),
        };
        if d.check.as_ref().and_then(|c| c.expires_at).is_some_and(|at| at <= now) {
            availability = Availability::Expired;
            for l in &mut links {
                if l.kind == "external" {
                    l.href = None;
                    l.availability = Availability::Expired;
                }
            }
        }
        let href = if links.len() == 1 { links[0].href.clone() } else { None };
        Ok(ResultView {
            delivery: d,
            kind,
            availability,
            href,
            links,
        })
    }

    pub(super) fn capture_delivery(
        &self,
        tx: &Transaction<'_>,
        before: &Ticket,
        t: &mut Ticket,
        actor: &str,
        input: &UpdateTicket,
    ) -> Result<()> {
        if input.result_check.is_none()
            && (t.status != "done"
                || (before.status == "done" && before.result == t.result && before.criteria == t.criteria))
        {
            return Ok(());
        }
        let origin: Option<String> = tx
            .query_row(
                "SELECT value FROM settings WHERE owner_id = ?1 AND key='public_url'",
                [self.owner_id()],
                |r| r.get(0),
            )
            .optional()?;
        let targets = delivery_targets(&t.result, origin.as_deref());
        ensure!(targets.len() <= 32, "invalid_result_check");
        if let Some(check) = &input.result_check {
            ensure!(
                actor == "operator"
                    && t.status == "done"
                    && targets
                        .iter()
                        .any(|target| matches!(reference(target), Reference::External(_)))
                    && !check.note.trim().is_empty()
                    && check.note.len() <= 2048,
                "invalid_result_check"
            );
        }
        let same_closed_result = before.status == "done" && before.result == t.result;
        // A later criterion revision cannot silently renew an earlier access check.
        let check = input.result_check.clone();
        let mut observations = Vec::new();
        if check.is_none() && !t.require_operator_access {
            for target in &targets {
                let Reference::External(url) = reference(target) else {
                    continue;
                };
                // A feed item cannot establish that its object URL is actually readable. GitHub's
                // authenticated object request can establish it, and we retain the exact observation.
                let observed = tx
                    .query_row(
                        "SELECT o.observed_at,o.digest,o.detail FROM native_work_observations o
                     JOIN native_work_rules r ON r.owner_id = ?1 AND r.hat_id=o.hat_id AND r.id=o.rule
                     JOIN native_work_links l ON l.owner_id = ?1 AND l.hat_id=o.hat_id AND l.url=o.url
                     WHERE o.owner_id = ?1 AND o.hat_id=?2 AND l.ticket_id=?3 AND o.url=?4
                     AND json_extract(r.config,'$.provider')='github' AND json_extract(r.config,'$.project')=?6 AND EXISTS(SELECT 1 FROM native_work_object_coverage c WHERE c.owner_id=?1 AND c.hat_id=o.hat_id AND c.url=o.url AND c.rule=o.rule AND c.issue IS NULL)
                     AND (r.credential IS NOT NULL OR EXISTS(SELECT 1 FROM hosts h WHERE h.owner_id=?1 AND h.id=json_extract(r.config,'$.observer_host_id') AND h.default_hat_id=o.hat_id AND h.revoked_at IS NULL))
                     AND r.next_check>?5 AND o.observed_at BETWEEN ?5-120 AND ?5 AND o.detail<>''
                     ORDER BY o.observed_at DESC LIMIT 1",
                        params![self.owner_id(), t.hat_id, t.id, url, t.updated_at, t.project],
                        |r| {
                            Ok(ResultObservation {
                                url: url.to_owned(),
                                at: r.get(0)?,
                                revision: r.get(1)?,
                                detail: r.get(2)?,
                            })
                        },
                    )
                    .optional()?;
                if let Some(record) = observed {
                    observations.push(record)
                }
            }
        }
        let d = Delivery {
            version: t.version,
            at: t.updated_at,
            actor: actor.to_owned(),
            result: t.result.clone(),
            criteria: t.criteria.clone(),
            targets,
            observations,
            check,
        };
        let view = self.result_view(tx, &t.hat_id, d, t.updated_at, true)?;
        if !same_closed_result || before.criteria != t.criteria {
            ensure!(
                matches!(
                    view.availability,
                    Availability::Available | Availability::Confirmed | Availability::Observed
                ),
                "ticket_result_unavailable"
            );
        }
        t.delivery = Some(view.delivery);
        Ok(())
    }

    pub fn ticket_results(&self, hat: &str, id: &str, before: Option<i64>) -> Result<ResultPage> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        self.get_ticket_in(&tx, hat, id)?;
        let mut records = {
            let mut stmt = tx.prepare(
                "SELECT json_extract(changes,'$.delivery') FROM work_ticket_history WHERE owner_id = ?1 AND hat_id=?2 AND ticket_id=?3 AND version<?4
                 AND json_type(changes,'$.delivery')='object' ORDER BY version DESC LIMIT 21",
            )?;
            stmt.query_map(params![self.owner_id(), hat, id, before.unwrap_or(i64::MAX)], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let more = records.len() > 20;
        records.truncate(20);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let results = records
            .into_iter()
            .map(|d| self.result_view(&tx, hat, serde_json::from_str(&d)?, now, false))
            .collect::<Result<Vec<_>>>()?;
        let next_before = more.then(|| results.last().expect("nonempty result page").delivery.version);
        Ok(ResultPage { results, next_before })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_public_origin_can_pin_absolute_artifact_links() {
        let local = "/api/sessions/s/artifacts/a/1";
        let foreign = format!("https://other.invalid{local}");
        let d = delivery_targets(
            &format!("Files: [first](https://collector.invalid{local}) and {foreign}."),
            Some("https://collector.invalid"),
        );
        assert_eq!(d, vec![local.to_owned(), foreign.clone()]);
        assert!(matches!(reference(&d[0]), Reference::Artifact { .. }));
        assert!(matches!(reference(&d[1]), Reference::External(_)));
        assert!(delivery_targets(&format!("//other.invalid{local}"), None).is_empty());
        assert_eq!(delivery_targets(&format!("Report ({foreign})"), None), vec![foreign]);
    }
}
