//! Fixed GitHub reads supported by Work observation hosts.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkGithubRead {
    Open {
        #[serde(default)]
        inventory: bool,
    },
    Closed {
        #[serde(default)]
        inventory: bool,
    },
    Pull {
        #[ts(type = "number")]
        number: u64,
    },
    Threads {
        #[ts(type = "number")]
        number: u64,
    },
    Tracked {
        #[ts(type = "number[]")]
        numbers: Vec<u64>,
    },
    /// Fixed read-only verifier, gated separately from ordinary GitHub reads.
    PackageVersion {
        #[ts(type = "number")]
        number: u64,
        head: String,
        expected: String,
        binding: String,
    },
    Issue {
        #[ts(type = "number")]
        number: u64,
    },
}

const DETAIL: &str = "
    number title body url createdAt updatedAt closedAt state isDraft mergeable
    mergeStateStatus reviewDecision headRefOid author { login }
    timelineItems(last:1,itemTypes:[READY_FOR_REVIEW_EVENT]) {
        nodes { ... on ReadyForReviewEvent { createdAt } }
    }
    labels(first:80) { nodes { name } pageInfo { hasNextPage } }
    comments(last:1) { nodes { id updatedAt } }
    reviews(last:1) { nodes { id state submittedAt } }
    reviewThreads(first:20) {
        pageInfo { hasNextPage endCursor }
        nodes { id isResolved isOutdated comments(last:1) { totalCount nodes { id updatedAt } } }
    }
    commits(last:1) { nodes { commit { statusCheckRollup { state } } } }
";

// Exact PR reads only. Keep the high fan-out inventory and tracking
// queries small. Missing fields on older hosts cannot attest a head.
const PROOF: &str = "
    id
    latestOpinionatedReviews(first:50,writersOnly:true) {
        totalCount pageInfo { hasNextPage }
        nodes { id state commit { oid } }
    }
    proofThreads: reviewThreads(first:50) {
        totalCount pageInfo { hasNextPage }
        nodes { id isResolved }
    }
    proofHead: commits(last:1) { nodes { commit { oid statusCheckRollup {
        state contexts(first:50) {
            totalCount pageInfo { hasNextPage }
            nodes {
                __typename
                ... on CheckRun { id status conclusion }
                ... on StatusContext { id state }
            }
        }
    } } } }
";

impl WorkGithubRead {
    /// Issue reads use the REST issue endpoint.
    pub fn query(&self) -> String {
        match self {
            Self::Issue { .. } | Self::PackageVersion { .. } => String::new(),
            Self::Pull { .. } => format!("query($o:String!,$r:String!,$n:Int!){{repository(owner:$o,name:$r){{pullRequest(number:$n){{{DETAIL} {PROOF}}}}}}}"),
            Self::Threads { .. } => "query($o:String!,$r:String!,$n:Int!,$c:String!){repository(owner:$o,name:$r){pullRequest(number:$n){reviewThreads(first:100,after:$c){nodes{id isResolved isOutdated comments(last:1){totalCount nodes{id updatedAt}}} pageInfo{hasNextPage endCursor}}}}}".into(),
            Self::Open { inventory } | Self::Closed { inventory } => {
                let fields = if *inventory { "number isDraft updatedAt closedAt author { login }" } else { DETAIL };
                let states = if matches!(self, Self::Open { .. }) { "[OPEN]" } else { "[CLOSED,MERGED]" };
                format!("query($o:String!,$r:String!,$after:String){{repository(owner:$o,name:$r){{pullRequests(first:50,states:{states},orderBy:{{field:UPDATED_AT,direction:DESC}},after:$after){{pageInfo{{hasNextPage endCursor}} nodes{{{fields}}}}}}}}}")
            }
            Self::Tracked { numbers } => {
                let parts: Vec<_> = numbers.iter().enumerate().map(|(i, n)| format!("p{i}:pullRequest(number:{n}){{{DETAIL}}}")).collect();
                format!("query($o:String!,$r:String!){{repository(owner:$o,name:$r){{{}}}}}", parts.join(" "))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_inventory_reads_keep_full_details() {
        for kind in ["open", "closed"] {
            let legacy: WorkGithubRead = serde_json::from_value(json!({"kind":kind})).unwrap();
            assert!(legacy.query().contains("reviewThreads"));
            let inventory: WorkGithubRead = serde_json::from_value(json!({"kind":kind,"inventory":true})).unwrap();
            let query = inventory.query();
            assert!(query.contains("closedAt author { login }"));
            assert!(!query.contains("reviewThreads"));
        }
    }

    #[test]
    fn old_hosts_can_decode_lightweight_requests() {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum LegacyRead {
            Open,
            Closed,
        }
        let request = serde_json::to_value(WorkGithubRead::Open { inventory: true }).unwrap();
        assert!(matches!(serde_json::from_value(request), Ok(LegacyRead::Open)));
    }
}
