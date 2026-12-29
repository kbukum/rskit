//! Tool approval, execution, timeout, retry, and context construction.

use std::time::Duration;

use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_resilience::Policy;
use rskit_tool::{Context, Registry, ToolInput, ToolResult};

/// Execution environment for the tool calls in a single agent turn — the tool
/// registry, optional resilience policy, and time bounds stay constant
/// across the turn and are grouped here rather than threaded positionally.
pub(crate) struct ToolExecution<'a> {
    pub(crate) tools: &'a Registry,
    pub(crate) policy: Option<Policy>,
    pub(crate) timeout: Duration,
    /// Bound on HITL approval, which the per-call timeout does not cover.
    pub(crate) approval_timeout: Duration,
}

impl ToolExecution<'_> {
    /// Approve the call once, then invoke it with the per-call timeout. Only tools hinted idempotent are retried.
    pub(crate) async fn execute(
        &self,
        tool_use_id: &str,
        name: &str,
        input: ToolInput,
    ) -> AppResult<ToolResult> {
        let mut ctx = Context::new();
        ctx.tool_use_id = tool_use_id.to_string();
        let call =
            tokio::time::timeout(self.approval_timeout, self.tools.prepare(name, &ctx, input))
                .await
                .unwrap_or_else(|_| {
                    Err(AppError::new(
                        ErrorCode::Timeout,
                        format!(
                            "approval of tool call to '{name}' exceeded the agent wall-clock budget"
                        ),
                    ))
                })?;

        let timeout = self.timeout;
        let invoke = || async {
            tokio::time::timeout(timeout, call.invoke(&ctx))
                .await
                .unwrap_or_else(|_| {
                    Err(AppError::new(
                        ErrorCode::Timeout,
                        format!("tool call to '{name}' timed out after {timeout:?}"),
                    ))
                })
        };

        match &self.policy {
            Some(policy) if call.definition().annotations.idempotent_hint == Some(true) => {
                policy.execute(invoke).await
            }
            Some(policy) => policy.without_retry().execute(invoke).await,
            None => invoke().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rskit_errors::{AppError, ErrorCode};
    use rskit_resilience::RetryPolicy;
    use rskit_schema::ValidationResult;
    use rskit_tool::{
        Annotations, Callable, Context, Decision, Definition, Envelope, HumanApproval,
        SensitivityEvaluator, ToolCall, ToolSchema, from_fn,
    };
    use schemars::JsonSchema;
    use serde::Deserialize;

    #[derive(Deserialize, JsonSchema)]
    struct EmptyInput {}

    struct RequireApproval;

    #[async_trait::async_trait]
    impl SensitivityEvaluator for RequireApproval {
        async fn evaluate(
            &self,
            _ctx: &Context,
            _call: &ToolCall,
            _envelope: &Envelope,
        ) -> AppResult<Decision> {
            Ok(Decision::RequireApproval("review".to_owned()))
        }
    }

    struct SlowApprover;

    #[async_trait::async_trait]
    impl HumanApproval for SlowApprover {
        async fn approve(
            &self,
            _ctx: &Context,
            _call: &ToolCall,
            _reason: &str,
        ) -> AppResult<bool> {
            tokio::time::sleep(Duration::from_secs(20)).await;
            Ok(true)
        }
    }

    struct Unreachable {
        definition: Definition,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Callable for Unreachable {
        fn definition(&self) -> &Definition {
            &self.definition
        }
        fn validate(&self, _input: &ToolInput) -> ValidationResult {
            ValidationResult {
                valid: true,
                errors: Vec::new(),
            }
        }
        async fn call(&self, _ctx: &Context, _input: ToolInput) -> AppResult<ToolResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(AppError::connection_failed("upstream"))
        }
    }

    async fn attempts_for(idempotent: Option<bool>) -> usize {
        let calls = Arc::new(AtomicUsize::new(0));
        let registry = Registry::new();
        registry
            .register(Box::new(Unreachable {
                definition: Definition {
                    name: "send".to_owned(),
                    description: "send".to_owned(),
                    input_schema: ToolSchema::new(serde_json::json!({"type": "object"})).unwrap(),
                    output_schema: None,
                    annotations: Annotations {
                        idempotent_hint: idempotent,
                        ..Annotations::default()
                    },
                    envelope: Envelope::default(),
                },
                calls: Arc::clone(&calls),
            }))
            .unwrap();
        let execution = ToolExecution {
            tools: &registry,
            policy: Some(
                Policy::new().with_retry(
                    RetryPolicy::new()
                        .with_max_attempts(3)
                        .with_initial_backoff(Duration::from_millis(1))
                        .with_jitter(0.0),
                ),
            ),
            timeout: Duration::from_secs(5),
            approval_timeout: Duration::from_mins(1),
        };
        execution
            .execute("tc_1", "send", ToolInput::empty())
            .await
            .unwrap_err();
        calls.load(Ordering::SeqCst)
    }

    #[tokio::test(start_paused = true)]
    async fn only_idempotent_tools_are_retried() {
        assert_eq!(attempts_for(None).await, 1);
        assert_eq!(attempts_for(Some(true)).await, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn approval_is_not_bounded_by_the_tool_timeout() {
        let registry = Registry::new()
            .with_sensitivity_evaluator(Arc::new(RequireApproval))
            .with_human_approval(Arc::new(SlowApprover));
        registry
            .register(
                from_fn("echo", "echo", |_ctx: Context, _input: EmptyInput| async {
                    Ok(rskit_tool::text_result("ok"))
                })
                .unwrap(),
            )
            .unwrap();
        let execution = ToolExecution {
            tools: &registry,
            policy: None,
            timeout: Duration::from_secs(5),
            approval_timeout: Duration::from_mins(1),
        };

        let result = execution.execute("tc_1", "echo", ToolInput::empty()).await;

        assert_eq!(result.unwrap().content, "ok");
    }

    #[tokio::test]
    async fn timeout_error_carries_tool_name_and_duration() {
        let registry = Registry::new();
        registry
            .register(
                from_fn(
                    "slow_tool",
                    "A tool that never completes in time",
                    move |_ctx: Context, _input: EmptyInput| async move {
                        tokio::time::sleep(Duration::from_mins(1)).await;
                        Ok(rskit_tool::text_result("done"))
                    },
                )
                .unwrap(),
            )
            .unwrap();

        let execution = ToolExecution {
            tools: &registry,
            policy: None,
            timeout: Duration::from_millis(50),
            approval_timeout: Duration::from_mins(1),
        };

        let err = execution
            .execute("tc_1", "slow_tool", ToolInput::empty())
            .await
            .expect_err("slow tool should time out");

        assert_eq!(err.code(), ErrorCode::Timeout);
        assert!(
            err.message().contains("slow_tool"),
            "timeout message must name the tool, got: {}",
            err.message()
        );
        assert!(
            err.message().contains("50ms"),
            "timeout message must include the timeout duration, got: {}",
            err.message()
        );
    }
}
