//! Runtime evaluation: deny-override, default-deny RBAC role grants and ABAC policy matching.

use std::collections::{HashMap, HashSet};

use rskit_errors::{AppError, AppResult};
use serde_json::Value;

use super::model::{
    AttributeSource, Condition, Decision, Effect, Operator, Permission, Policy, Request, Role,
};
use crate::checker::Checker;
use crate::matcher::match_any;

/// Canonical RBAC + ABAC engine with deny-override and default-deny semantics.
#[derive(Debug, Clone)]
pub struct Engine {
    roles: HashMap<String, Role>,
    policies: Vec<Policy>,
}

impl Engine {
    /// Construct an engine from roles and policies.
    ///
    /// Rejects malformed rules: a policy needs at least one action and resource, and each condition needs a key and either one value (`equals`, `not_equals`), at least one value (`one_of`), or a complete attribute comparison without literal values.
    pub fn new(roles: Vec<Role>, policies: Vec<Policy>) -> AppResult<Self> {
        for policy in &policies {
            if policy.actions.is_empty() || policy.resources.is_empty() {
                return Err(AppError::invalid_input(
                    "policy",
                    format!("policy {:?} needs actions and resources", policy.name),
                ));
            }
            validate_conditions(&policy.conditions)?;
        }
        let mut indexed_roles = HashMap::with_capacity(roles.len());
        for role in roles {
            if role.name.is_empty() {
                return Err(AppError::invalid_input(
                    "role.name",
                    "role name is required",
                ));
            }
            for permission in &role.permissions {
                validate_conditions(&permission.conditions)?;
            }
            if indexed_roles.insert(role.name.clone(), role).is_some() {
                return Err(AppError::invalid_input("role.name", "duplicate role"));
            }
        }
        Ok(Self {
            roles: indexed_roles,
            policies,
        })
    }

    /// Evaluate a request.
    ///
    /// Deny policies are evaluated before role grants and allow policies.
    /// Object-level constraints that should limit a role should be attached to the role [`Permission`];
    /// constraints that must override any broad grant should be modeled as deny policies.
    /// A condition whose attribute is missing counts as met for deny policies and as unmet for grants, so missing data never widens access.
    #[must_use]
    pub fn authorize(&self, request: &Request) -> Decision {
        // 1. Deny policies always take precedence.
        for policy in &self.policies {
            if policy.effect == Effect::Deny && policy.matches(request, true) {
                return Decision {
                    allowed: false,
                    reason: String::from("denied by policy"),
                };
            }
        }

        // 2. RBAC role grants are checked before ABAC allow policies.
        if self.role_allows(request, &request.subject.roles, &mut HashSet::new()) {
            return Decision {
                allowed: true,
                reason: String::from("allowed by role grant"),
            };
        }

        // 3. ABAC allow policies.
        for policy in &self.policies {
            if policy.effect == Effect::Allow && policy.matches(request, false) {
                return Decision {
                    allowed: true,
                    reason: String::from("allowed by policy"),
                };
            }
        }

        Decision {
            allowed: false,
            reason: String::from("default deny"),
        }
    }

    fn role_allows(
        &self,
        request: &Request,
        role_names: &[String],
        visited: &mut HashSet<String>,
    ) -> bool {
        for role_name in role_names {
            if !visited.insert(role_name.clone()) {
                continue;
            }
            let Some(role) = self.roles.get(role_name) else {
                continue;
            };
            if role
                .permissions
                .iter()
                .any(|permission| permission.matches_request(request))
            {
                return true;
            }
            if self.role_allows(request, &role.inherits, visited) {
                return true;
            }
        }
        false
    }
}

impl Checker for Engine {
    fn authorize(&self, request: &Request) -> Decision {
        Self::authorize(self, request)
    }
}

impl Permission {
    fn matches_request(&self, request: &Request) -> bool {
        self.matches(&request.resource.resource_type, &request.action)
            && conditions_hold(&self.conditions, request, false)
    }
}

impl Policy {
    fn matches(&self, request: &Request, when_unknown: bool) -> bool {
        match_dimension(&self.resources, &request.resource.resource_type)
            && match_dimension(&self.actions, &request.action)
            && conditions_hold(&self.conditions, request, when_unknown)
    }
}

fn conditions_hold(conditions: &[Condition], request: &Request, when_unknown: bool) -> bool {
    conditions
        .iter()
        .all(|condition| condition.evaluate(request).unwrap_or(when_unknown))
}

fn validate_conditions(conditions: &[Condition]) -> AppResult<()> {
    for condition in conditions {
        let comparison = condition.compare_source.is_some() || condition.compare_key.is_some();
        let valid = !condition.key.is_empty()
            && if comparison {
                condition.compare_source.is_some()
                    && condition
                        .compare_key
                        .as_deref()
                        .is_some_and(|key| !key.is_empty())
                    && condition.values.is_empty()
            } else {
                match condition.operator {
                    Operator::Equals | Operator::NotEquals => condition.values.len() == 1,
                    Operator::OneOf => !condition.values.is_empty(),
                }
            };
        if !valid {
            return Err(AppError::invalid_input(
                "condition",
                format!("malformed condition on {:?}", condition.key),
            ));
        }
    }
    Ok(())
}

impl Condition {
    /// `None` when a referenced attribute is missing, so the outcome is unknown.
    fn evaluate(&self, request: &Request) -> Option<bool> {
        let actual = attribute_value(request, self.source, &self.key)?;

        if let (Some(compare_source), Some(compare_key)) =
            (self.compare_source, self.compare_key.as_deref())
        {
            let other = attribute_value(request, compare_source, compare_key)?;
            Some(match self.operator {
                Operator::Equals => actual == other,
                Operator::NotEquals => actual != other,
                Operator::OneOf => match &other {
                    Value::Array(items) => items.contains(&actual),
                    _ => actual == other,
                },
            })
        } else {
            Some(match self.operator {
                Operator::Equals => self.values.first() == Some(&actual),
                Operator::NotEquals => self.values.first() != Some(&actual),
                Operator::OneOf => self.values.contains(&actual),
            })
        }
    }
}

fn match_dimension(patterns: &[String], value: &str) -> bool {
    !patterns.is_empty() && match_any(patterns, value)
}

fn attribute_value(request: &Request, source: AttributeSource, key: &str) -> Option<Value> {
    match source {
        AttributeSource::Subject => {
            if key == "id" {
                return (!request.subject.id.is_empty())
                    .then(|| Value::String(request.subject.id.clone()));
            }
            request.subject.attributes.get(key).cloned()
        }
        AttributeSource::Resource => match key {
            "id" => (!request.resource.id.is_empty())
                .then(|| Value::String(request.resource.id.clone())),
            "type" => (!request.resource.resource_type.is_empty())
                .then(|| Value::String(request.resource.resource_type.clone())),
            _ => request.resource.attributes.get(key).cloned(),
        },
        AttributeSource::Context => request.context.get(key).cloned(),
    }
}
