//! Callable trait — type-erased tool interface.

use async_trait::async_trait;
use rskit_errors::AppResult;
use rskit_schema::ValidationResult;

use crate::context::Context;
use crate::definition::{Annotations, Definition};
use crate::io::ToolInput;
use crate::result::ToolResult;

/// Type-erased tool interface for heterogeneous registries.
#[async_trait]
pub trait Callable: Send + Sync {
    /// Return the tool's metadata.
    fn definition(&self) -> &Definition;

    /// Validate input against the tool's input schema.
    fn validate(&self, input: &ToolInput) -> ValidationResult;

    /// Execute the tool with a context and JSON input.
    async fn call(&self, ctx: &Context, input: ToolInput) -> AppResult<ToolResult>;
}

/// Replace a tool's behavioral hints, for example to mark a [`from_fn`](crate::from_fn()) tool idempotent so it may be retried.
#[must_use]
pub fn with_annotations(tool: Box<dyn Callable>, annotations: Annotations) -> Box<dyn Callable> {
    let mut definition = tool.definition().clone();
    definition.annotations = annotations;
    Box::new(Annotated { tool, definition })
}

struct Annotated {
    tool: Box<dyn Callable>,
    definition: Definition,
}

#[async_trait]
impl Callable for Annotated {
    fn definition(&self) -> &Definition {
        &self.definition
    }

    fn validate(&self, input: &ToolInput) -> ValidationResult {
        self.tool.validate(input)
    }

    async fn call(&self, ctx: &Context, input: ToolInput) -> AppResult<ToolResult> {
        self.tool.call(ctx, input).await
    }
}
