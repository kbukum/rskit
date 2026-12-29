//! Human-in-the-loop (HITL) evaluation for tool dispatch.
//!
//! Every tool invocation flows through stages:
//! authz → sensitivity → (if `RequireApproval`) human approval → invoke.
//! This module defines the `sensitivity` and `approval` stages.
//! `authz` is owned by `rskit_authz::Decider` and wired at the boundary (e.g. `rskit-mcp::Server`),
//! not here, to preserve module layering.

use async_trait::async_trait;
use regex::Regex;
use rskit_errors::{AppError, AppResult};
use rskit_schema::Json;

use crate::context::Context;
use crate::envelope::{Envelope, SensitiveMatcher, SensitivePredicate};
use crate::io::ToolInput;

/// One tool invocation as seen by the HITL stages.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// Registered tool name.
    pub name: String,
    /// Validated tool input.
    pub input: ToolInput,
}

/// Sensitivity decision returned by a [`SensitivityEvaluator`].
#[derive(Debug, Clone)]
pub enum Decision {
    /// Proceed to invocation.
    Allow,
    /// Reject with the given reason.
    Deny(String),
    /// Defer to a [`HumanApproval`] before invocation; the reason explains why.
    RequireApproval(String),
}

/// Evaluator for the *sensitivity* stage of HITL.
///
/// Implementations decide whether a tool call is sensitive given the call's input
/// and the tool's declared `Envelope.sensitive_invocations` predicates.
#[async_trait]
pub trait SensitivityEvaluator: Send + Sync {
    /// Evaluate a tool call against the given envelope.
    async fn evaluate(
        &self,
        ctx: &Context,
        call: &ToolCall,
        envelope: &Envelope,
    ) -> AppResult<Decision>;
}

/// Default evaluator that denies any tool call whose input matches one of the envelope's `sensitive_invocations` predicates.
///
/// "Deny on sensitive" is the safe default per D10. To allow such calls,
/// install a custom evaluator that returns `RequireApproval`
/// and pair it with a non-default [`HumanApproval`].
#[derive(Debug, Default, Clone)]
pub struct DenyOnSensitive;

#[async_trait]
impl SensitivityEvaluator for DenyOnSensitive {
    async fn evaluate(
        &self,
        _ctx: &Context,
        call: &ToolCall,
        envelope: &Envelope,
    ) -> AppResult<Decision> {
        for predicate in &envelope.sensitive_invocations {
            if predicate_matches(&call.input, predicate)? {
                return Ok(Decision::Deny(format!(
                    "tool {:?} matches sensitive predicate at {:?}",
                    call.name, predicate.jsonpath
                )));
            }
        }
        Ok(Decision::Allow)
    }
}

/// Human approval gate consulted when [`SensitivityEvaluator`] returns [`Decision::RequireApproval`].
#[async_trait]
pub trait HumanApproval: Send + Sync {
    /// Return `true` to proceed with invocation, `false` to deny.
    async fn approve(&self, ctx: &Context, call: &ToolCall, reason: &str) -> AppResult<bool>;
}

/// Default approval gate that always denies.
///
/// Per D10, `DenyHumanApproval` is the canonical default — there is no auto-approval.
/// Replace with a real gate (CLI prompt, web UI hand-off, async ticket queue) at composition time.
#[derive(Debug, Default, Clone)]
pub struct DenyHumanApproval;

#[async_trait]
impl HumanApproval for DenyHumanApproval {
    async fn approve(&self, _ctx: &Context, _call: &ToolCall, _reason: &str) -> AppResult<bool> {
        Ok(false)
    }
}

/// Translate a [`Decision::Deny`] (or post-approval rejection) into a typed `AppError` with the `Forbidden` code.
#[must_use]
pub fn denied_error(reason: impl Into<String>) -> AppError {
    AppError::forbidden(reason.into())
}

fn predicate_matches(input: &ToolInput, predicate: &SensitivePredicate) -> AppResult<bool> {
    let value = match select_jsonpath(input.as_json(), &predicate.jsonpath) {
        Selection::Missing => return Ok(false),
        // The predicate cannot be applied to each element, so treat the call as sensitive.
        Selection::Array => return Ok(true),
        Selection::Value(value) => value,
    };
    // A value of the wrong type cannot be checked, so it counts as sensitive.
    Ok(match &predicate.matcher {
        SensitiveMatcher::Exists => true,
        SensitiveMatcher::Equals(expected) => value == expected,
        SensitiveMatcher::Regex(pattern) => {
            let regex = compile_regex(pattern)?;
            value.as_str().is_none_or(|text| regex.is_match(text))
        }
        SensitiveMatcher::Gt(threshold) => value.as_f64().is_none_or(|n| n > *threshold),
        SensitiveMatcher::Lt(threshold) => value.as_f64().is_none_or(|n| n < *threshold),
    })
}

/// Rejects predicates that could silently never match.
pub(crate) fn validate_predicate(predicate: &SensitivePredicate) -> AppResult<()> {
    let path = strip_root(&predicate.jsonpath);
    if !path.is_empty()
        && path
            .split('.')
            .any(|segment| segment.is_empty() || segment.contains(['[', ']', '*']))
    {
        return Err(AppError::invalid_input(
            "sensitive_invocations",
            format!("unsupported jsonpath {:?}", predicate.jsonpath),
        ));
    }
    match &predicate.matcher {
        SensitiveMatcher::Regex(pattern) => compile_regex(pattern).map(drop),
        SensitiveMatcher::Gt(threshold) | SensitiveMatcher::Lt(threshold)
            if !threshold.is_finite() =>
        {
            Err(AppError::invalid_input(
                "sensitive_invocations",
                "threshold must be finite",
            ))
        }
        _ => Ok(()),
    }
}

fn compile_regex(pattern: &str) -> AppResult<Regex> {
    Regex::new(pattern).map_err(|error| {
        AppError::invalid_input(
            "sensitive_invocations",
            format!("invalid regex {pattern:?}"),
        )
        .with_cause(error)
    })
}

enum Selection<'a> {
    Missing,
    Array,
    Value(&'a Json),
}

fn strip_root(path: &str) -> &str {
    let trimmed = path.trim();
    let after_root = trimmed.strip_prefix('$').unwrap_or(trimmed);
    after_root.strip_prefix('.').unwrap_or(after_root)
}

fn select_jsonpath<'a>(value: &'a Json, path: &str) -> Selection<'a> {
    let path = strip_root(path);
    if path.is_empty() {
        return Selection::Value(value);
    }
    let mut cursor = value;
    for segment in path.split('.') {
        match cursor {
            Json::Object(map) => match map.get(segment) {
                Some(next) => cursor = next,
                None => return Selection::Missing,
            },
            Json::Array(_) => return Selection::Array,
            _ => return Selection::Missing,
        }
    }
    Selection::Value(cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::{Envelope, SensitiveMatcher, SensitivePredicate};
    use serde_json::json;

    fn call(input: Json) -> ToolCall {
        ToolCall {
            name: "demo".to_owned(),
            input: ToolInput::new(input).unwrap(),
        }
    }

    fn envelope(predicates: Vec<SensitivePredicate>) -> Envelope {
        Envelope {
            sensitive_invocations: predicates,
            ..Envelope::default()
        }
    }

    #[tokio::test]
    async fn deny_on_sensitive_allows_when_no_predicates() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let decision = evaluator
            .evaluate(&ctx, &call(json!({"a": 1})), &Envelope::default())
            .await
            .unwrap();
        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn deny_on_sensitive_denies_when_exists_predicate_matches() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![SensitivePredicate {
            jsonpath: "$.password".to_owned(),
            matcher: SensitiveMatcher::Exists,
        }]);
        let decision = evaluator
            .evaluate(&ctx, &call(json!({"password": "x"})), &env)
            .await
            .unwrap();
        assert!(matches!(decision, Decision::Deny(_)));
    }

    #[tokio::test]
    async fn deny_on_sensitive_allows_when_predicate_misses() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![SensitivePredicate {
            jsonpath: "$.password".to_owned(),
            matcher: SensitiveMatcher::Exists,
        }]);
        let decision = evaluator
            .evaluate(&ctx, &call(json!({"name": "alice"})), &env)
            .await
            .unwrap();
        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn deny_on_sensitive_uses_equals_matcher() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![SensitivePredicate {
            jsonpath: "$.action".to_owned(),
            matcher: SensitiveMatcher::Equals(json!("delete")),
        }]);
        let allow = evaluator
            .evaluate(&ctx, &call(json!({"action": "read"})), &env)
            .await
            .unwrap();
        assert!(matches!(allow, Decision::Allow));
        let deny = evaluator
            .evaluate(&ctx, &call(json!({"action": "delete"})), &env)
            .await
            .unwrap();
        assert!(matches!(deny, Decision::Deny(_)));
    }

    #[tokio::test]
    async fn deny_on_sensitive_uses_gt_matcher() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![SensitivePredicate {
            jsonpath: "$.amount".to_owned(),
            matcher: SensitiveMatcher::Gt(100.0),
        }]);
        let deny = evaluator
            .evaluate(&ctx, &call(json!({"amount": 200})), &env)
            .await
            .unwrap();
        assert!(matches!(deny, Decision::Deny(_)));
        let allow = evaluator
            .evaluate(&ctx, &call(json!({"amount": 50})), &env)
            .await
            .unwrap();
        assert!(matches!(allow, Decision::Allow));
    }

    #[tokio::test]
    async fn deny_on_sensitive_uses_lt_and_regex_matchers() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![
            SensitivePredicate {
                jsonpath: "$.risk".to_owned(),
                matcher: SensitiveMatcher::Lt(0.25),
            },
            SensitivePredicate {
                jsonpath: "$.email".to_owned(),
                matcher: SensitiveMatcher::Regex(".*@example.com".to_owned()),
            },
        ]);

        let low_risk = evaluator
            .evaluate(&ctx, &call(json!({"risk": 0.1})), &env)
            .await
            .unwrap();
        assert!(matches!(low_risk, Decision::Deny(_)));

        let matching_email = evaluator
            .evaluate(&ctx, &call(json!({"email": "dev@example.com"})), &env)
            .await
            .unwrap();
        assert!(matches!(matching_email, Decision::Deny(_)));

        let allowed = evaluator
            .evaluate(&ctx, &call(json!({"risk": 0.8, "email": "dev.test"})), &env)
            .await
            .unwrap();
        assert!(matches!(allowed, Decision::Allow));
    }

    #[tokio::test]
    async fn deny_on_sensitive_ignores_missing_paths() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();
        let env = envelope(vec![
            SensitivePredicate {
                jsonpath: "$.nested.missing".to_owned(),
                matcher: SensitiveMatcher::Exists,
            },
            SensitivePredicate {
                jsonpath: "$.other.count".to_owned(),
                matcher: SensitiveMatcher::Gt(1.0),
            },
        ]);

        let decision = evaluator
            .evaluate(&ctx, &call(json!({"nested": {"label": 7}})), &env)
            .await
            .unwrap();

        assert!(matches!(decision, Decision::Allow));
    }

    #[tokio::test]
    async fn deny_on_sensitive_supports_root_path_and_non_object_miss() {
        let evaluator = DenyOnSensitive;
        let ctx = Context::new();

        let root_env = envelope(vec![SensitivePredicate {
            jsonpath: "$".to_owned(),
            matcher: SensitiveMatcher::Exists,
        }]);
        let denied = evaluator
            .evaluate(&ctx, &call(json!({"present": true})), &root_env)
            .await
            .expect("root path evaluates");
        assert!(matches!(denied, Decision::Deny(_)));

        let miss_env = envelope(vec![SensitivePredicate {
            jsonpath: "$.nested.value".to_owned(),
            matcher: SensitiveMatcher::Exists,
        }]);
        let allowed = evaluator
            .evaluate(&ctx, &call(json!({"nested": 1})), &miss_env)
            .await
            .expect("non-object traversal misses");
        assert!(matches!(allowed, Decision::Allow));
    }

    #[test]
    fn missing_paths_are_not_sensitive() {
        assert!(matches!(
            select_jsonpath(&json!({"nested": 1}), "$.nested.value"),
            Selection::Missing
        ));
    }

    #[tokio::test]
    async fn deny_on_sensitive_uses_real_regex_and_fails_closed_on_type_mismatch() {
        let env = envelope(vec![
            SensitivePredicate {
                jsonpath: "$.command".to_owned(),
                matcher: SensitiveMatcher::Regex(r"^(rm|dd)\s".to_owned()),
            },
            SensitivePredicate {
                jsonpath: "$.amount".to_owned(),
                matcher: SensitiveMatcher::Gt(100.0),
            },
        ]);
        for input in [
            json!({"command": "rm -rf /"}),
            json!({"command": ["rm", "-rf"]}),
            json!({"amount": "1000000"}),
        ] {
            let decision = DenyOnSensitive
                .evaluate(&Context::new(), &call(input.clone()), &env)
                .await
                .unwrap();
            assert!(matches!(decision, Decision::Deny(_)), "{input}");
        }
    }

    #[tokio::test]
    async fn deny_on_sensitive_errors_on_an_invalid_regex() {
        let env = envelope(vec![SensitivePredicate {
            jsonpath: "$.command".to_owned(),
            matcher: SensitiveMatcher::Regex("(".to_owned()),
        }]);

        let result = DenyOnSensitive
            .evaluate(&Context::new(), &call(json!({"command": "x"})), &env)
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn deny_human_approval_and_denied_error_are_safe_defaults() {
        let approver = DenyHumanApproval;
        let decision = approver
            .approve(&Context::new(), &call(json!({})), "reason")
            .await
            .expect("default approval should be infallible");
        assert!(!decision);
        assert_eq!(
            denied_error("no").code(),
            rskit_errors::ErrorCode::Forbidden
        );
    }

    #[tokio::test]
    async fn deny_human_approval_returns_false() {
        let approver = DenyHumanApproval;
        let ctx = Context::new();
        let result = approver
            .approve(&ctx, &call(json!({})), "needs review")
            .await
            .unwrap();
        assert!(!result);
    }
}
