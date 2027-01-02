//! Durable, hat-scoped operator work. Session attempts have independent lifetimes.
mod api;
mod relationships;
mod results;
pub use relationships::DependencyBlocker;
pub use results::{Delivery, ResultCheck, ResultPage};
mod store;
pub(crate) use store::OperatorInstruction;

pub use api::router;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    pub text: String,
    #[serde(default)]
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub url: String,
    pub provider: String,
    #[serde(default)]
    pub external_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History {
    pub version: i64,
    pub actor: String,
    pub at: i64,
    pub summary: String,
    pub changes: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub projection: Option<crate::work_runner::projection::Projection>,
    pub id: String,
    pub hat_id: String,
    pub project: String,
    pub version: i64,
    pub reviewed_version: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_blockers: Vec<DependencyBlocker>,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional_title: bool,
    pub description: String,
    pub original_request: String,
    #[serde(default)]
    pub authority: String,
    #[serde(default)]
    pub require_operator_access: bool,
    pub criteria: Vec<Criterion>,
    pub steps: Vec<Step>,
    pub labels: Vec<String>,
    pub milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan_resources: Vec<String>,
    pub parent_id: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    pub source: Option<Source>,
    /// How many external objects besides `source` link to this ticket. The
    /// list fills it so a card can show "+N"; the stored body never carries it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub linked_sources: i64,
    pub priority: i32,
    pub status: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual_gate: bool,
    pub archived: bool,
    pub next_action: String,
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<History>,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn project() -> String {
    "default".to_owned()
}
fn priority() -> i32 {
    2
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTicket {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_runner_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional_title: bool,
    pub request_key: String,
    pub title: String,
    #[serde(default = "project")]
    pub project: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub original_request: Option<String>,
    #[serde(default)]
    pub authority: String,
    #[serde(default)]
    pub require_operator_access: bool,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub milestone: Option<String>,
    #[serde(skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    pub plan_resources: Vec<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default = "priority")]
    pub priority: i32,
}

fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateTicket {
    pub request_key: String,
    pub expected_version: i64,
    pub title: Option<String>,
    pub description: Option<String>,
    pub criteria: Option<Vec<Criterion>>,
    pub steps: Option<Vec<Step>>,
    pub labels: Option<Vec<String>>,
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    pub milestone: Option<Option<String>>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub plan_resources: Option<Vec<String>>,
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<Option<String>>,
    pub dependencies: Option<Vec<String>>,
    pub scope_confirmed: bool,
    pub authority: Option<String>,
    pub require_operator_access: Option<bool>,
    pub status: Option<String>,
    pub priority: Option<i32>,
    pub archived: Option<bool>,
    pub next_action: Option<String>,
    pub result: Option<String>,
    pub result_check: Option<ResultCheck>,
}

#[derive(Serialize)]
pub struct TicketPage {
    pub tickets: Vec<Ticket>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CategoryChange {
    pub project: String,
    pub kind: String,
    pub name: String,
    pub action: String,
    pub new_name: Option<String>,
    pub request_key: String,
}
#[derive(Default, Serialize)]
pub struct Categories {
    pub labels: Vec<String>,
    pub milestones: Vec<String>,
}

#[cfg(test)]
mod tests;
