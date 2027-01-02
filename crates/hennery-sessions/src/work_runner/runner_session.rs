use anyhow::{Result, ensure};
use hennery_proto::{
    delegation_host::{ConfigCompleteness, ConfigEvidence},
    frames::{ConfigValue, SessionConfig},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Overrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<Effort>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Effort {
    axis: EffortAxis,
    value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EffortAxis {
    Effort,
    ReasoningEffort,
}

impl Overrides {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            [
                self.model.as_deref(),
                self.mode.as_deref(),
                self.effort.as_ref().map(|e| e.value.as_str())
            ]
            .into_iter()
            .flatten()
            .all(|id| !id.is_empty() && id.len() <= 256 && id.trim() == id && !id.chars().any(char::is_control)),
            "invalid"
        );
        Ok(())
    }

    pub(super) fn apply(&self, config: &mut SessionConfig) {
        if self.model.is_some() {
            config.model.clone_from(&self.model);
        }
        if self.mode.is_some() {
            config.mode.clone_from(&self.mode);
        }
        if let Some(effort) = &self.effort {
            let axis = match effort.axis {
                EffortAxis::Effort => "effort",
                EffortAxis::ReasoningEffort => "reasoning_effort",
            };
            config.axes.insert(axis.into(), ConfigValue::Id(effort.value.clone()));
        }
    }
}

#[derive(Serialize)]
pub(super) struct Launch {
    requested: SessionConfig,
    pub(super) actual: Option<SessionConfig>,
    pub(super) confirmed: bool,
    error: Option<String>,
}

impl Launch {
    pub(super) fn read(
        requested: Option<String>,
        proof: Option<String>,
        generation: Option<i64>,
        error: Option<String>,
    ) -> Result<Option<Self>> {
        let Some(requested) = requested else { return Ok(None) };
        let requested: SessionConfig = serde_json::from_str(&requested)?;
        let evidence = proof
            .map(|raw| serde_json::from_str::<ConfigEvidence>(&raw))
            .transpose()?
            .filter(|e| {
                i64::try_from(e.attach_generation)
                    .ok()
                    .is_some_and(|actual| Some(actual) == generation)
                    && e.config_revision > 0
            });
        let confirmed = evidence.as_ref().is_some_and(|e| {
            e.completeness == ConfigCompleteness::Complete
                && crate::delegation_dispatch::configuration_mismatch(&requested, &e.actual).is_none()
        });
        Ok(Some(Self {
            requested,
            actual: evidence.map(|e| e.actual),
            confirmed,
            error,
        }))
    }
}

pub(super) fn attempts_in(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    ticket: &str,
    before: i64,
    limit: i64,
) -> Result<Vec<super::Attempt>> {
    let mut statement = tx.prepare(
        "SELECT a.generation,a.session_id,a.phase,a.checkpoint,coalesce(a.next_check,a.retry_after),a.started_at,a.host_id,a.agent,a.cwd,
                a.launch_config,e.evidence,e.attach_generation,coalesce(s.configuration_error,o.code,s.failure_reason),
                EXISTS(SELECT 1 FROM work_manual_runs m WHERE m.owner_id=a.owner_id
                   AND m.ticket_id=a.ticket_id AND m.generation=a.generation),a.feedback,a.effect_pending,a.outcome_check
         FROM work_attempts a
         LEFT JOIN session_attach_evidence e ON e.owner_id=a.owner_id AND e.session_id=a.session_id
         LEFT JOIN sessions s ON s.owner_id=a.owner_id AND s.id=a.session_id
         LEFT JOIN session_operations o ON o.owner_id=a.owner_id AND o.operation_id=a.session_id
         WHERE a.owner_id=?1 AND a.ticket_id=?2 AND a.generation<?3 ORDER BY a.generation DESC LIMIT ?4",
    )?;
    let mut rows = statement.query(rusqlite::params![owner, ticket, before, limit])?;
    let mut attempts = Vec::new();
    while let Some(r) = rows.next()? {
        attempts.push(super::Attempt {
            generation: r.get(0)?,
            manual: r.get(13)?,
            effect_pending: r.get(15)?,
            outcome_check: r
                .get::<_, Option<String>>(16)?
                .map(|v| serde_json::from_str(&v))
                .transpose()?,
            session_id: r.get(1)?,
            phase: r.get(2)?,
            checkpoint: r.get(3)?,
            feedback: r
                .get::<_, Option<String>>(14)?
                .map(|v| serde_json::from_str(&v))
                .transpose()?,
            next_check: r.get(4)?,
            started_at: r.get(5)?,
            host_id: r.get(6)?,
            agent: r.get(7)?,
            cwd: r.get(8)?,
            launch: Launch::read(r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?)?,
        });
    }
    Ok(attempts)
}
