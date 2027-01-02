//! A conservative predicate on a single GitHub PR observation. No text
//! supplied by the worker or the author of the PR can satisfy it.
use serde_json::{Value, json};
use std::collections::HashSet;

fn complete(v: &Value) -> Option<&[Value]> {
    let rows = v["nodes"].as_array()?;
    let mut ids = HashSet::new();
    (rows.len() <= 50
        && v["totalCount"] == rows.len()
        && v["pageInfo"]["hasNextPage"] == false
        && rows
            .iter()
            .all(|n| n["id"].as_str().is_some_and(|id| !id.is_empty() && ids.insert(id))))
    .then_some(rows)
}

pub(crate) fn valid_head(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn ci(p: &Value, head: &str) -> &'static str {
    let Some([node]) = p["proofHead"]["nodes"].as_array().map(Vec::as_slice) else {
        return "unverified";
    };
    let commit = &node["commit"];
    if commit["oid"] != head {
        return "wrong_head";
    }
    let rollup = &commit["statusCheckRollup"];
    if p.pointer("/commits/nodes/0/commit/statusCheckRollup/state") != rollup.get("state") {
        return "inconsistent";
    }
    let Some(rows) = complete(&rollup["contexts"]) else {
        return "unverified";
    };
    if rows.is_empty() {
        return "unverified";
    }
    match rollup["state"].as_str() {
        Some("ERROR" | "FAILURE") => "failed",
        Some("PENDING" | "EXPECTED") => "pending",
        Some("SUCCESS")
            if rows.iter().all(|n| match n["__typename"].as_str() {
                Some("CheckRun") => n["status"] == "COMPLETED" && n["conclusion"] == "SUCCESS",
                Some("StatusContext") => n["state"] == "SUCCESS",
                _ => false,
            }) =>
        {
            "passed"
        }
        _ => "unverified",
    }
}

fn review(p: &Value, head: &str) -> &'static str {
    let (Some(reviews), Some(threads)) = (complete(&p["latestOpinionatedReviews"]), complete(&p["proofThreads"]))
    else {
        return "unverified";
    };
    if threads.iter().any(|n| n["isResolved"] != true) {
        return "unresolved";
    }
    match p["reviewDecision"].as_str() {
        Some("CHANGES_REQUESTED") => "changes_requested",
        Some("REVIEW_REQUIRED") => "pending",
        Some("APPROVED") if !reviews.is_empty() && reviews.iter().all(|n| n["state"] == "APPROVED") => {
            if reviews.iter().all(|n| n["commit"]["oid"] == head) {
                "approved"
            } else {
                "wrong_head"
            }
        }
        _ => "unverified",
    }
}

pub(crate) fn evaluate(p: &Value, expected: &str) -> Value {
    if !valid_head(expected) || p["headRefOid"] != expected {
        return json!({"state":"head_changed"});
    }
    let ci = ci(p, expected);
    let review = review(p, expected);
    let state = if p["state"] != "OPEN" || p["isDraft"] != false {
        "not_ready"
    } else if ci != "passed" {
        "wait_ci"
    } else if review != "approved" {
        "wait_review"
    } else {
        "passed"
    };
    json!({"state":state,"ci":ci,"review":review,"head":expected})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page(rows: Vec<Value>) -> Value {
        json!({"pageInfo":{"hasNextPage":false},"totalCount":rows.len(),"nodes":rows})
    }
    fn pull() -> Value {
        let head = "a".repeat(40);
        let contexts = page(vec![
            json!({"id":"test","__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}),
            json!({"id":"status","__typename":"StatusContext","state":"SUCCESS"}),
        ]);
        json!({"state":"OPEN","isDraft":false,"headRefOid":head,"reviewDecision":"APPROVED",
            "commits":{"nodes":[{"commit":{"statusCheckRollup":{"state":"SUCCESS"}}}]},
            "proofHead":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"state":"SUCCESS","contexts":contexts}}}]},
            "proofThreads":page(vec![]),"latestOpinionatedReviews":page(vec![json!({"id":"approval","state":"APPROVED","commit":{"oid":head}})])})
    }
    #[test]
    fn success_requires_both_kinds_of_complete_evidence_on_the_same_head() {
        let head = "a".repeat(40);
        let old = "b".repeat(40);
        assert_eq!(evaluate(&pull(), &head)["state"], "passed");
        assert_eq!(evaluate(&pull(), &old)["state"], "head_changed");
        for (path, value) in [
            ("/state", json!("MERGED")),
            ("/isDraft", json!(true)),
            ("/proofHead/nodes/0/commit/oid", json!(old)),
            ("/proofHead/nodes/0/commit/statusCheckRollup/contexts", page(vec![])),
            (
                "/proofHead/nodes/0/commit/statusCheckRollup/contexts/nodes/0/conclusion",
                json!("SKIPPED"),
            ),
            (
                "/proofHead/nodes/0/commit/statusCheckRollup/contexts/nodes/1/state",
                json!("FAILURE"),
            ),
            (
                "/proofHead/nodes/0/commit/statusCheckRollup/contexts/nodes/1/id",
                json!("test"),
            ),
            ("/commits/nodes/0/commit/statusCheckRollup/state", json!("PENDING")),
            ("/latestOpinionatedReviews/nodes/0/commit/oid", json!(old)),
            ("/latestOpinionatedReviews/pageInfo/hasNextPage", json!(true)),
            ("/latestOpinionatedReviews/totalCount", json!(9)),
            ("/reviewDecision", Value::Null),
            ("/reviewDecision", json!("CHANGES_REQUESTED")),
            ("/proofThreads", page(vec![json!({"id":"thread","isResolved":false})])),
            ("/proofThreads", Value::Null),
            ("/proofHead", Value::Null),
        ] {
            let mut p = pull();
            *p.pointer_mut(path).unwrap() = value;
            assert_ne!(evaluate(&p, &head)["state"], "passed", "{path}");
        }
    }
}
