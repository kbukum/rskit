//! Concurrent-safe tool registry.

use parking_lot::RwLock;
use rskit_ai::semconv;
use rskit_component::{Component, Health};
use rskit_errors::{AppError, AppResult, ErrorCode};
use rskit_observability::set_span_attribute;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use tokio::task::{JoinError, JoinSet};
use tracing::Instrument;

use crate::callable::Callable;
use crate::context::Context;
use crate::definition::{Definition, ExecutionHint};
use crate::hitl::{
    Decision, HumanApproval, SensitivityEvaluator, ToolCall, denied_error, validate_predicate,
};
use crate::io::ToolInput;
use crate::result::ToolResult;

/// Options for passive batch tool execution.
#[derive(Debug, Clone, Copy)]
pub struct BatchOptions {
    /// Maximum number of concurrent calls. Values below 1 are treated as 1.
    pub concurrency: usize,
    /// On the first error, start no more calls and abort those in flight.
    pub fail_fast: bool,
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            concurrency: 1,
            fail_fast: true,
        }
    }
}

/// The sensitivity and approval stages shared by every dispatch.
#[derive(Clone, Default)]
struct Hitl {
    sensitivity: Option<Arc<dyn SensitivityEvaluator>>,
    approval: Option<Arc<dyn HumanApproval>>,
}

impl Hitl {
    async fn check(&self, tool: &dyn Callable, ctx: &Context, input: &ToolInput) -> AppResult<()> {
        let Some(evaluator) = &self.sensitivity else {
            return Ok(());
        };
        let definition = tool.definition();
        let call = ToolCall {
            name: definition.name.clone(),
            input: input.clone(),
        };
        match evaluator.evaluate(ctx, &call, &definition.envelope).await? {
            Decision::Allow => Ok(()),
            Decision::Deny(reason) => Err(denied_error(reason)),
            Decision::RequireApproval(reason) => match &self.approval {
                Some(approver) => {
                    if approver.approve(ctx, &call, &reason).await? {
                        Ok(())
                    } else {
                        Err(denied_error(format!("human approval rejected: {reason}")))
                    }
                }
                None => Err(denied_error(format!(
                    "approval required but no approver configured: {reason}"
                ))),
            },
        }
    }
}

/// Thread-safe registry of callable tools.
///
/// Optionally wires the HITL stages (per locked decision D10):
/// `sensitivity → (if RequireApproval) human approval → invoke`.
/// The authorization stage is owned by the boundary (`rskit-mcp`, etc.) and is not enforced here;
/// this preserves module layering.
pub struct Registry {
    tools: RwLock<HashMap<String, Arc<dyn Callable>>>,
    hitl: Hitl,
}

impl Registry {
    /// Create a new empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            hitl: Hitl::default(),
        }
    }

    /// Inject a sensitivity evaluator. When unset, no sensitivity checks run.
    #[must_use]
    pub fn with_sensitivity_evaluator(mut self, evaluator: Arc<dyn SensitivityEvaluator>) -> Self {
        self.hitl.sensitivity = Some(evaluator);
        self
    }

    /// Inject a human-approval gate. When unset, `RequireApproval` decisions are treated as denials.
    #[must_use]
    pub fn with_human_approval(mut self, approval: Arc<dyn HumanApproval>) -> Self {
        self.hitl.approval = Some(approval);
        self
    }

    /// Register a tool. Returns error on empty name, duplicate, or a malformed sensitive predicate.
    pub fn register(&self, tool: Box<dyn Callable>) -> AppResult<()> {
        let name = tool.definition().name.clone();
        if name.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "tool name must not be empty",
            ));
        }
        for predicate in &tool.definition().envelope.sensitive_invocations {
            validate_predicate(predicate)?;
        }
        let mut tools = self.tools.write();
        if tools.contains_key(&name) {
            return Err(AppError::new(
                ErrorCode::AlreadyExists,
                format!("tool already registered: {name:?}"),
            ));
        }
        tools.insert(name, Arc::from(tool));
        drop(tools);
        Ok(())
    }

    /// Get a tool by name.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Callable>> {
        self.tools.read().get(name).cloned()
    }

    /// List all registered tool definitions.
    pub fn list(&self) -> Vec<Definition> {
        self.tools
            .read()
            .values()
            .map(|t| t.definition().clone())
            .collect()
    }

    /// List all registered tool names.
    pub fn names(&self) -> Vec<String> {
        self.tools.read().keys().cloned().collect()
    }

    /// Call a tool by name with a context.
    /// Runs the HITL stages (sensitivity → human approval) if configured before invoking the tool.
    pub async fn call(&self, name: &str, ctx: &Context, input: ToolInput) -> AppResult<ToolResult> {
        self.dispatch(name, ctx, input, true).await
    }

    /// Call a tool after the caller has already validated the input schema.
    ///
    /// This still runs HITL stages before invoking the tool,
    /// but skips the schema validation pass performed by [`Registry::call`].
    pub async fn call_validated(
        &self,
        name: &str,
        ctx: &Context,
        input: ToolInput,
    ) -> AppResult<ToolResult> {
        self.dispatch(name, ctx, input, false).await
    }

    /// Run lookup, input validation and the HITL stages, returning the call ready to invoke.
    ///
    /// Splitting preparation from [`PreparedCall::invoke`] lets a caller bound or retry the invocation without bounding or repeating human approval.
    pub async fn prepare(
        &self,
        name: &str,
        ctx: &Context,
        input: ToolInput,
    ) -> AppResult<PreparedCall> {
        let span = call_span(name, ctx);
        PreparedCall::prepare(self.get(name), name, &self.hitl, ctx, input, true, span).await
    }

    /// The single dispatch pipeline: preparation then invocation. Owns its state so it can be spawned.
    fn dispatch(
        &self,
        name: &str,
        ctx: &Context,
        input: ToolInput,
        validate_input: bool,
    ) -> impl Future<Output = AppResult<ToolResult>> + Send + 'static {
        let span = call_span(name, ctx);
        let tool = self.get(name);
        let hitl = self.hitl.clone();
        let name = name.to_owned();
        let ctx = ctx.clone();
        async move {
            let call = PreparedCall::prepare(tool, &name, &hitl, &ctx, input, validate_input, span)
                .await?;
            call.invoke(&ctx).await
        }
    }

    /// Search for tools whose name or description contains the query (case-insensitive).
    pub fn search(&self, query: &str) -> Vec<Definition> {
        let q = query.to_lowercase();
        self.tools
            .read()
            .values()
            .filter_map(|t| {
                let def = t.definition();
                if def.name.to_lowercase().contains(&q)
                    || def.description.to_lowercase().contains(&q)
                {
                    Some(def.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Filter tools by `execution_hint` annotation.
    pub fn filter_by_execution_hint(&self, hint: ExecutionHint) -> Vec<Definition> {
        self.tools
            .read()
            .values()
            .filter_map(|t| {
                let def = t.definition();
                (def.annotations.execution_hint.effective() == hint.effective())
                    .then(|| def.clone())
            })
            .collect()
    }

    /// Call multiple tools with caller-supplied concurrency policy.
    /// Each call goes through the same stages as [`Registry::call`].
    ///
    /// Returns one result per call, in call order. With [`BatchOptions::fail_fast`], the first error aborts the calls in flight and starts no more; unfinished calls report [`ErrorCode::Cancelled`] and may have partially run. Dropping the returned future aborts every call.
    pub async fn call_batch(
        &self,
        calls: Vec<(&str, ToolInput)>,
        ctx: &Context,
        options: BatchOptions,
    ) -> Vec<AppResult<ToolResult>> {
        let concurrency = options.concurrency.max(1);
        let mut results = std::iter::repeat_with(|| None)
            .take(calls.len())
            .collect::<Vec<_>>();
        let mut queued = calls.into_iter().enumerate();
        let mut tasks = JoinSet::new();
        let mut indexes = HashMap::new();
        loop {
            while tasks.len() < concurrency
                && let Some((index, (name, input))) = queued.next()
            {
                let task = tasks.spawn(self.dispatch(name, ctx, input, true));
                indexes.insert(task.id(), index);
            }
            let Some(joined) = tasks.join_next_with_id().await else {
                break;
            };
            let failed = record(&mut results, &indexes, joined);
            if failed && options.fail_fast {
                break;
            }
        }
        tasks.abort_all();
        while let Some(joined) = tasks.join_next_with_id().await {
            record(&mut results, &indexes, joined);
        }

        results
            .into_iter()
            .map(|result| {
                result.unwrap_or_else(|| {
                    Err(AppError::cancelled("tool batch after an earlier failure"))
                })
            })
            .collect()
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.read().len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.tools.read().is_empty()
    }

    /// Check if a tool is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.tools.read().contains_key(name)
    }
}

/// A call that passed lookup, input validation and HITL.
pub struct PreparedCall {
    tool: Arc<dyn Callable>,
    input: ToolInput,
    span: tracing::Span,
}

impl PreparedCall {
    async fn prepare(
        tool: Option<Arc<dyn Callable>>,
        name: &str,
        hitl: &Hitl,
        ctx: &Context,
        input: ToolInput,
        validate_input: bool,
        span: tracing::Span,
    ) -> AppResult<Self> {
        let tool = async {
            let tool = tool.ok_or_else(|| {
                AppError::new(ErrorCode::NotFound, format!("tool not found: {name:?}"))
            })?;
            if validate_input {
                validate_tool_input(tool.as_ref(), &input)?;
            }
            hitl.check(tool.as_ref(), ctx, &input).await?;
            Ok::<_, AppError>(tool)
        }
        .instrument(span.clone())
        .await?;
        Ok(Self { tool, input, span })
    }

    /// The tool's definition.
    #[must_use]
    pub fn definition(&self) -> &Definition {
        self.tool.definition()
    }

    /// Invoke the tool. It may be called again to retry an idempotent tool.
    pub async fn invoke(&self, ctx: &Context) -> AppResult<ToolResult> {
        self.tool
            .call(ctx, self.input.clone())
            .instrument(self.span.clone())
            .await
    }
}

fn call_span(name: &str, ctx: &Context) -> tracing::Span {
    let span = tracing::info_span!(
        "tool.call",
        "gen_ai.operation.name" = semconv::Operation::ToolCall.as_str(),
        "gen_ai.tool.name" = name,
        "tool.use_id" = %ctx.tool_use_id,
    );
    set_span_attribute(
        &span,
        semconv::OPERATION_NAME,
        semconv::Operation::ToolCall.as_str(),
    );
    set_span_attribute(&span, semconv::TOOL_NAME, name);
    span
}

/// Store a joined call's outcome and report whether it failed. Aborted calls stay unrecorded.
fn record(
    results: &mut [Option<AppResult<ToolResult>>],
    indexes: &HashMap<tokio::task::Id, usize>,
    joined: Result<(tokio::task::Id, AppResult<ToolResult>), JoinError>,
) -> bool {
    let (id, result) = match joined {
        Ok((id, result)) => (id, result),
        Err(error) if error.is_cancelled() => return false,
        Err(error) => (
            error.id(),
            Err(AppError::new(
                ErrorCode::Internal,
                format!("tool task failed: {error}"),
            )),
        ),
    };
    let failed = result.is_err();
    if let Some(slot) = indexes.get(&id).and_then(|&index| results.get_mut(index)) {
        *slot = Some(result);
    }
    failed
}

fn validate_tool_input(tool: &dyn Callable, input: &ToolInput) -> AppResult<()> {
    let validation = tool.validate(input);
    if validation.valid {
        return Ok(());
    }
    let mut details = validation
        .errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    if details.is_empty() {
        details = String::from("schema validation failed");
    }
    Err(AppError::new(
        ErrorCode::InvalidInput,
        format!(
            "invalid tool input for {}: {details}",
            tool.definition().name
        ),
    ))
}

#[async_trait::async_trait]
impl Component for Registry {
    fn name(&self) -> &'static str {
        "rskit-tool.registry"
    }

    async fn start(&self) -> AppResult<()> {
        Ok(())
    }

    async fn stop(&self) -> AppResult<()> {
        Ok(())
    }

    fn health(&self) -> Health {
        Health::healthy(self.name())
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::definition::Definition;
    use crate::envelope::{Envelope, SensitiveMatcher, SensitivePredicate};
    use crate::hitl::{DenyHumanApproval, DenyOnSensitive};
    use crate::result::ToolResult;
    use serde_json::json;

    struct StubTool {
        def: Definition,
        valid: bool,
    }

    #[async_trait::async_trait]
    impl Callable for StubTool {
        fn definition(&self) -> &Definition {
            &self.def
        }
        fn validate(&self, _input: &ToolInput) -> rskit_schema::ValidationResult {
            rskit_schema::ValidationResult {
                valid: self.valid,
                errors: Vec::new(),
            }
        }
        async fn call(&self, _ctx: &Context, input: ToolInput) -> AppResult<ToolResult> {
            Ok(ToolResult {
                output: Some(crate::ToolOutput::from(input.into_json())),
                content: "ok".to_owned(),
                is_error: false,
                metadata: crate::ToolMetadata::new(),
            })
        }
    }

    fn stub(name: &str, env: Envelope) -> Box<dyn Callable> {
        Box::new(StubTool {
            def: Definition {
                name: name.to_owned(),
                description: "stub".to_owned(),
                input_schema: crate::ToolSchema::new(json!({"type": "object"})).unwrap(),
                output_schema: None,
                annotations: crate::Annotations::default(),
                envelope: env,
            },
            valid: true,
        })
    }

    fn invalid_stub(name: &str) -> Box<dyn Callable> {
        Box::new(StubTool {
            def: Definition {
                name: name.to_owned(),
                description: "stub".to_owned(),
                input_schema: crate::ToolSchema::new(json!({"type": "object"})).unwrap(),
                output_schema: None,
                annotations: crate::Annotations::default(),
                envelope: Envelope::default(),
            },
            valid: false,
        })
    }

    #[tokio::test]
    async fn register_rejects_empty_name() {
        let registry = Registry::new();
        let err = registry
            .register(stub("", Envelope::default()))
            .expect_err("empty name rejected");
        assert_eq!(err.code(), ErrorCode::InvalidInput);
    }

    #[tokio::test]
    async fn register_rejects_malformed_sensitive_predicates() {
        let registry = Registry::new();
        for (jsonpath, matcher) in [
            ("$.msg", SensitiveMatcher::Regex("(".to_owned())),
            ("$.items[0]", SensitiveMatcher::Exists),
            ("$.nested.", SensitiveMatcher::Exists),
            ("$.amount", SensitiveMatcher::Gt(f64::NAN)),
        ] {
            let env = Envelope {
                sensitive_invocations: vec![SensitivePredicate {
                    jsonpath: jsonpath.to_owned(),
                    matcher,
                }],
                ..Envelope::default()
            };
            let err = registry
                .register(stub("bad", env))
                .expect_err("malformed predicate rejected");
            assert_eq!(err.code(), ErrorCode::InvalidInput, "{jsonpath}");
        }
    }

    #[tokio::test]
    async fn deny_on_sensitive_blocks_dispatch() {
        let env = Envelope {
            sensitive_invocations: vec![SensitivePredicate {
                jsonpath: "$.msg".to_owned(),
                matcher: SensitiveMatcher::Exists,
            }],
            ..Envelope::default()
        };
        let registry = Registry::new().with_sensitivity_evaluator(Arc::new(DenyOnSensitive));
        registry.register(stub("danger", env)).unwrap();

        let ctx = Context::new();
        let err = registry
            .call(
                "danger",
                &ctx,
                ToolInput::new(json!({"msg": "hi"})).unwrap(),
            )
            .await
            .expect_err("sensitive call denied");
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    #[tokio::test]
    async fn allow_when_no_sensitive_predicate_matches() {
        let registry = Registry::new().with_sensitivity_evaluator(Arc::new(DenyOnSensitive));
        registry
            .register(stub("safe", Envelope::default()))
            .unwrap();

        let ctx = Context::new();
        let result = registry
            .call("safe", &ctx, ToolInput::new(json!({"msg": "hi"})).unwrap())
            .await
            .unwrap();
        assert!(!result.is_error);
    }

    #[tokio::test]
    async fn require_approval_with_deny_human_rejects() {
        struct AlwaysApprove;
        #[async_trait::async_trait]
        impl SensitivityEvaluator for AlwaysApprove {
            async fn evaluate(
                &self,
                _ctx: &Context,
                _call: &ToolCall,
                _envelope: &Envelope,
            ) -> AppResult<Decision> {
                Ok(Decision::RequireApproval("policy".into()))
            }
        }
        let registry = Registry::new()
            .with_sensitivity_evaluator(Arc::new(AlwaysApprove))
            .with_human_approval(Arc::new(DenyHumanApproval));
        registry.register(stub("any", Envelope::default())).unwrap();

        let ctx = Context::new();
        let err = registry
            .call("any", &ctx, ToolInput::new(json!({"msg": "x"})).unwrap())
            .await
            .expect_err("denied by human approval default");
        assert_eq!(err.code(), ErrorCode::Forbidden);
    }

    #[tokio::test]
    async fn invalid_input_without_details_uses_fallback_message() {
        let registry = Registry::new();
        registry
            .register(invalid_stub("broken"))
            .expect("register invalid stub");

        let err = registry
            .call("broken", &Context::new(), ToolInput::empty())
            .await
            .expect_err("invalid input rejected");

        assert_eq!(
            err.message(),
            "invalid tool input for broken: schema validation failed"
        );
    }

    #[tokio::test]
    async fn call_validated_skips_schema_validation() {
        let registry = Registry::new();
        registry
            .register(invalid_stub("prechecked"))
            .expect("register invalid stub");

        let result = registry
            .call_validated("prechecked", &Context::new(), ToolInput::empty())
            .await
            .expect("prevalidated call skips schema validation");

        assert!(!result.is_error);
    }

    #[tokio::test]
    async fn call_batch_clamps_zero_concurrency_and_continues_when_not_fail_fast() {
        let registry = Registry::new();
        registry.register(stub("ok", Envelope::default())).unwrap();
        registry.register(invalid_stub("invalid")).unwrap();

        let results = registry
            .call_batch(
                vec![
                    ("missing", ToolInput::empty()),
                    ("ok", ToolInput::new(json!({"id": 1})).unwrap()),
                    ("invalid", ToolInput::empty()),
                ],
                &Context::new(),
                BatchOptions {
                    concurrency: 0,
                    fail_fast: false,
                },
            )
            .await;

        assert_eq!(results.len(), 3);
        assert_eq!(results[0].as_ref().unwrap_err().code(), ErrorCode::NotFound);
        assert_eq!(
            results[1].as_ref().unwrap().output.as_ref().unwrap()["id"],
            1
        );
        assert_eq!(
            results[2].as_ref().unwrap_err().code(),
            ErrorCode::InvalidInput
        );
    }

    #[tokio::test]
    async fn call_batch_stops_after_first_failure_when_fail_fast() {
        let registry = Registry::new();
        registry.register(stub("ok", Envelope::default())).unwrap();

        let results = registry
            .call_batch(
                vec![
                    ("missing", ToolInput::empty()),
                    ("ok", ToolInput::new(json!({"id": 1})).unwrap()),
                ],
                &Context::new(),
                BatchOptions {
                    concurrency: 1,
                    fail_fast: true,
                },
            )
            .await;

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].as_ref().unwrap_err().code(), ErrorCode::NotFound);
        assert_eq!(
            results[1].as_ref().unwrap_err().code(),
            ErrorCode::Cancelled
        );
    }

    #[tokio::test(start_paused = true)]
    async fn call_batch_fail_fast_aborts_calls_in_flight() {
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let registry = Registry::new();
        let done = Arc::clone(&finished);
        registry
            .register(
                crate::from_fn(
                    "slow",
                    "slow side effect",
                    move |_ctx: Context, _input: EmptyInput| {
                        let done = Arc::clone(&done);
                        async move {
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            done.store(true, std::sync::atomic::Ordering::SeqCst);
                            Ok(crate::text_result("done"))
                        }
                    },
                )
                .unwrap(),
            )
            .unwrap();

        let results = registry
            .call_batch(
                vec![
                    ("missing", ToolInput::empty()),
                    ("slow", ToolInput::empty()),
                ],
                &Context::new(),
                BatchOptions {
                    concurrency: 2,
                    fail_fast: true,
                },
            )
            .await;
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;

        assert!(!finished.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            results[1].as_ref().unwrap_err().code(),
            ErrorCode::Cancelled
        );
    }

    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct EmptyInput {}

    #[tokio::test]
    async fn call_requires_approval_denies_without_approver_and_allows_with_approval() {
        struct NeedsApproval;

        #[async_trait::async_trait]
        impl SensitivityEvaluator for NeedsApproval {
            async fn evaluate(
                &self,
                _ctx: &Context,
                _call: &ToolCall,
                _envelope: &Envelope,
            ) -> AppResult<Decision> {
                Ok(Decision::RequireApproval("sensitive".to_owned()))
            }
        }

        struct AllowApproval;

        #[async_trait::async_trait]
        impl HumanApproval for AllowApproval {
            async fn approve(
                &self,
                _ctx: &Context,
                _call: &ToolCall,
                reason: &str,
            ) -> AppResult<bool> {
                Ok(reason == "sensitive")
            }
        }

        let denied = Registry::new().with_sensitivity_evaluator(Arc::new(NeedsApproval));
        denied.register(stub("tool", Envelope::default())).unwrap();
        let err = denied
            .call("tool", &Context::new(), ToolInput::empty())
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Forbidden);
        assert!(
            err.message()
                .contains("approval required but no approver configured")
        );

        let allowed = Registry::new()
            .with_sensitivity_evaluator(Arc::new(NeedsApproval))
            .with_human_approval(Arc::new(AllowApproval));
        allowed.register(stub("tool", Envelope::default())).unwrap();
        let result = allowed
            .call("tool", &Context::new(), ToolInput::empty())
            .await
            .unwrap();
        assert!(!result.is_error);
    }

    #[tokio::test]
    async fn batch_hitl_covers_deny_and_approval_paths() {
        struct NeedsApproval;

        #[async_trait::async_trait]
        impl SensitivityEvaluator for NeedsApproval {
            async fn evaluate(
                &self,
                _ctx: &Context,
                _call: &ToolCall,
                _envelope: &Envelope,
            ) -> AppResult<Decision> {
                Ok(Decision::RequireApproval("batch".to_owned()))
            }
        }

        struct AllowApproval;

        #[async_trait::async_trait]
        impl HumanApproval for AllowApproval {
            async fn approve(
                &self,
                _ctx: &Context,
                _call: &ToolCall,
                reason: &str,
            ) -> AppResult<bool> {
                Ok(reason == "batch")
            }
        }

        let denied = Registry::new().with_sensitivity_evaluator(Arc::new(DenyOnSensitive));
        denied
            .register(stub(
                "danger",
                Envelope {
                    sensitive_invocations: vec![SensitivePredicate {
                        jsonpath: "$.secret".to_owned(),
                        matcher: SensitiveMatcher::Exists,
                    }],
                    ..Envelope::default()
                },
            ))
            .unwrap();
        let denied_results = denied
            .call_batch(
                vec![("danger", ToolInput::new(json!({"secret": true})).unwrap())],
                &Context::new(),
                BatchOptions::default(),
            )
            .await;
        assert_eq!(
            denied_results[0].as_ref().unwrap_err().code(),
            ErrorCode::Forbidden
        );

        let missing_approval = Registry::new().with_sensitivity_evaluator(Arc::new(NeedsApproval));
        missing_approval
            .register(stub("tool", Envelope::default()))
            .unwrap();
        let missing_results = missing_approval
            .call_batch(
                vec![("tool", ToolInput::empty())],
                &Context::new(),
                BatchOptions::default(),
            )
            .await;
        assert_eq!(
            missing_results[0].as_ref().unwrap_err().code(),
            ErrorCode::Forbidden
        );

        let allowed = Registry::new()
            .with_sensitivity_evaluator(Arc::new(NeedsApproval))
            .with_human_approval(Arc::new(AllowApproval));
        allowed.register(stub("tool", Envelope::default())).unwrap();
        let allowed_results = allowed
            .call_batch(
                vec![("tool", ToolInput::empty())],
                &Context::new(),
                BatchOptions::default(),
            )
            .await;
        assert!(!allowed_results[0].as_ref().unwrap().is_error);
    }

    #[tokio::test]
    async fn default_registry_component_lifecycle_is_healthy() {
        let registry = Registry::default();

        assert_eq!(registry.name(), "rskit-tool.registry");
        registry.start().await.expect("start succeeds");
        assert_eq!(registry.health().name, "rskit-tool.registry");
        registry.stop().await.expect("stop succeeds");
    }
}
