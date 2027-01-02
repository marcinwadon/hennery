//! Bound the materialised project. Resolve id and key aliases before
//! comparing the old and proposed graphs, including implicit child edges.
use super::{BTreeMap, BTreeSet, ChangeSet, ManifestTicket, Metadata, Plan, Ticket, bounded, project_tools::Reference};
use anyhow::{Context, Result, ensure};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

#[derive(Default)]
struct Project {
    ids: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
    tickets: BTreeMap<String, Ticket>,
    protected: BTreeSet<String>,
}
fn named(key: &str) -> String {
    format!("key:{key}")
}

impl Project {
    fn load(tx: &Transaction<'_>, o: &str, h: &str, p: &str) -> Result<Self> {
        let mut project = Self::default();
        let args = params![o, h, p];
        let mut q=tx.prepare("SELECT external_key,ticket_id FROM work_import_keys WHERE owner_id=?1 AND hat_id=?2 AND project=?3 LIMIT 4097")?;
        for entry in q.query_map(args, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (key, id) = entry?;
            project.names.insert(id.clone(), named(&key));
            project.ids.insert(key, id);
        }
        ensure!(project.ids.len() <= 4096, "plan_large");
        let mut q=tx.prepare("SELECT t.body,
             EXISTS(SELECT 1 FROM work_attempts a WHERE a.owner_id=?1 AND a.ticket_id=t.id) OR
             EXISTS(SELECT 1 FROM native_work_links l WHERE l.owner_id=?1 AND l.hat_id=?2 AND l.ticket_id=t.id) OR
             EXISTS(SELECT 1 FROM work_ticket_dependencies d JOIN work_tickets x ON x.id=d.ticket_id AND x.owner_id=?1 AND x.hat_id=?2
                 WHERE d.owner_id=?1 AND d.hat_id=?2 AND d.dependency_id=t.id AND x.project<>?3)
             FROM work_tickets t WHERE t.owner_id=?1 AND t.hat_id=?2 AND t.project=?3 LIMIT 2049")?;
        let mut size = 0;
        for row in q.query_map(args, |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))? {
            let (raw, protected) = row?;
            size += raw.len();
            ensure!(size <= 8 * 1024 * 1024 && project.tickets.len() < 2048, "plan_large");
            let t: Ticket = serde_json::from_str(&raw)?;
            if protected
                || t.status != "paused"
                || t.archived
                || t.source.is_some()
                || !t.authority.is_empty()
                || t.require_operator_access
                || t.delivery.is_some()
            {
                project.protected.insert(t.id.clone());
            }
            project
                .names
                .entry(t.id.clone())
                .or_insert_with(|| format!("id:{}", t.id));
            project.tickets.insert(t.id.clone(), t);
        }
        Ok(project)
    }
    fn name(&self, id: &str) -> Result<String> {
        ensure!(self.tickets.contains_key(id), "plan_reference");
        self.names.get(id).cloned().context("plan_reference")
    }
    fn current(&self, t: &Ticket) -> Result<Value> {
        let deps = t
            .dependencies
            .iter()
            .map(|id| self.name(id))
            .collect::<Result<BTreeSet<_>>>()?;
        Ok(
            json!({"title":t.title,"description":t.description,"milestone":t.milestone,"manual_gate":t.manual_gate,
            "resources":t.plan_resources,"dependencies":deps,"criteria":t.criteria.iter().map(|c|&c.text).collect::<Vec<_>>()}),
        )
    }
}

pub(super) fn compare(
    tx: &Transaction<'_>,
    o: &str,
    h: &str,
    plan: &Plan,
    manifest: BTreeMap<String, ManifestTicket>,
) -> Result<ChangeSet> {
    let project = Project::load(tx, o, h, &plan.project)?;
    let mut diff = ChangeSet {
        rows: vec![],
        additions: vec![],
        metadata: BTreeMap::new(),
        edits: vec![],
        ids: project.ids.clone(),
        versions: BTreeMap::new(),
        conflicts: false,
        revision: 0,
        digest: String::new(),
    };
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    let mut children = Vec::new();
    for (id, t) in &project.tickets {
        let name = project.name(id)?;
        diff.versions.insert(id.clone(), t.version);
        if let Some(parent) = &t.parent_id {
            children.push((project.name(parent)?, name.clone()));
        }
        edges.insert(
            name,
            t.dependencies
                .iter()
                .map(|id| project.name(id))
                .collect::<Result<_>>()?,
        );
    }
    let previous = edges.clone();
    let mut rows = BTreeMap::new();
    let mut edits = BTreeSet::new();
    for row in &plan.tickets {
        let key = &row.ticket.external_key;
        let item = &manifest[key];
        ensure!(
            row.milestone.as_ref().is_none_or(|m| bounded(m, 200))
                && row
                    .resources
                    .iter()
                    .all(|r| matches!(r.as_str(), "device" | "simulator" | "offline" | "checkout")),
            "invalid"
        );
        let mut resources = row.resources.clone();
        resources.sort();
        resources.dedup();
        ensure!(resources.len() == row.resources.len(), "invalid");
        let mut deps = BTreeSet::new();
        for r in &item.dependencies {
            let name = match r {
                Reference::Id(id) => project.name(id)?,
                Reference::Key(k) if manifest.contains_key(k) => named(k),
                Reference::Key(k) => project.name(project.ids.get(k).context("plan_reference")?)?,
            };
            ensure!(deps.insert(name), "plan_duplicate");
        }
        let title = item.title.trim();
        let proposed = json!({"title":title,"description":item.description,"milestone":row.milestone,"resources":resources,
            "criteria":item.criteria.iter().map(|c|&c.text).collect::<Vec<_>>(),"manual_gate":item.manual_gate,"dependencies":deps});
        diff.metadata.insert(
            key.clone(),
            Metadata {
                milestone: row.milestone.clone(),
                resources,
            },
        );
        edges.insert(named(key), deps);
        let mut data = json!({"key":key,"proposed":proposed});
        let mut conflicts = vec![];
        if let Some(id) = project.ids.get(key) {
            if let Some(t) = project.tickets.get(id) {
                let current = project.current(t)?;
                data["current"] = json!({"version":t.version,"definition":current});
                let changed = proposed != current;
                if row.expected_version.is_some_and(|v| v != t.version) || changed && row.expected_version.is_none() {
                    conflicts.push("Set expected_version to the reviewed current version.");
                }
                if changed {
                    edits.insert(named(key));
                    if t.manual_gate != item.manual_gate {
                        conflicts.push("A plan cannot change the gate type.")
                    }
                    if project.protected.contains(id) {
                        conflicts.push("Only untouched paused native tickets can be edited.")
                    }
                }
            } else {
                conflicts.push("This key belonged to a deleted ticket. Choose another key.")
            }
        } else {
            if row.expected_version.is_some() {
                conflicts.push("No current version exists for this key.")
            }
            diff.additions.push(item.clone());
        }
        data["conflicts"] = json!(conflicts);
        diff.conflicts |= !conflicts.is_empty();
        rows.insert(named(key), data);
    }
    for (parent, child) in children {
        edges.get_mut(&parent).context("plan_reference")?.insert(child);
    }
    // No implicit changes to a live/closed dependent through an edited prerequisite.
    let mut protected = project
        .protected
        .iter()
        .map(|id| project.name(id))
        .collect::<Result<Vec<_>>>()?;
    let protected_names = protected.iter().cloned().collect::<BTreeSet<_>>();
    let mut seen = BTreeSet::new();
    while let Some(node) = protected.pop() {
        if !seen.insert(node.clone()) {
            continue;
        }
        if edits.contains(&node) && !protected_names.contains(&node) {
            diff.conflicts = true;
            rows.get_mut(&node).context("invalid")?["conflicts"] = json!(["A protected ticket depends on this work."]);
        }
        if let Some(deps) = previous.get(&node) {
            protected.extend(deps.iter().cloned());
        }
        if let Some(deps) = edges.get(&node) {
            protected.extend(deps.iter().cloned());
        }
    }
    // Kahn's algorithm. An unresolved row must never be treated as an addition.
    let mut reverse = BTreeMap::<String, Vec<String>>::new();
    let mut ready = BTreeSet::new();
    for (name, deps) in &edges {
        if deps.is_empty() {
            ready.insert(name.clone());
        }
        for dep in deps {
            reverse.entry(dep.clone()).or_default().push(name.clone());
        }
    }
    while let Some(node) = ready.pop_first() {
        if let Some(row) = rows.remove(&node) {
            if edits.contains(&node) {
                diff.edits.push(row["key"].as_str().context("invalid")?.to_owned());
            }
            diff.rows.push(row);
        }
        for parent in reverse.remove(&node).unwrap_or_default() {
            let deps = edges.get_mut(&parent).context("plan_reference")?;
            deps.remove(&node);
            if deps.is_empty() {
                ready.insert(parent);
            }
        }
    }
    for (name, mut row) in rows {
        diff.conflicts = true;
        let mut path = vec![&name];
        let mut seen = BTreeSet::new();
        while seen.insert(*path.last().context("invalid")?) {
            let next = edges
                .get(*path.last().context("invalid")?)
                .and_then(|d| d.first())
                .context("plan_reference")?;
            path.push(next);
        }
        let path = path.into_iter().map(String::as_str).collect::<Vec<_>>().join(" → ");
        row["conflicts"] = json!([format!("Dependency cycle via {path}")]);
        diff.rows.push(row);
    }
    ensure!(serde_json::to_vec(&diff.rows)?.len() <= 1024 * 1024, "plan_large");
    Ok(diff)
}
