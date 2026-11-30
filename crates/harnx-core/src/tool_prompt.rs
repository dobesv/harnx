//! Server-owned instructions and request-only tool presentation.

use crate::tool::ToolDeclaration;
use anyhow::{ensure, Context, Result};
use minijinja::value::Serde;
use minijinja::{Environment, UndefinedBehavior, Value};
use schemars::{
    transform::{transform_subschemas, Transform},
    Schema,
};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashSet};

/// Runtime metadata kept off persisted declarations and provider wire payloads.
#[derive(Clone, Debug, Default)]
pub struct ToolPrompt {
    /// Server identity; the built-in subagent integration uses one shared owner.
    pub server: String,
    pub template: String,
    pub model_description: Option<String>,
    pub compact_parameters: bool,
    /// Commands available through the synthesized Bash tool.
    pub inner_tools: Vec<ToolDeclaration>,
}

/// Render each participating server once, ordered by server identity.
pub fn instructions(tools: &[ToolDeclaration]) -> Result<String> {
    // A server template sees only tool catalogs, never agent/session variables,
    // user principals or ambient environment data from the agent renderer.
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_debug(true);
    let bash_tools: Vec<_> = tools
        .iter()
        .filter_map(|t| t.prompt.as_ref())
        .flat_map(|p| p.inner_tools.iter())
        .collect();
    let available: Vec<_> = tools.iter().chain(bash_tools.iter().copied()).collect();
    let templates = server_templates(&available)?;
    let mut blocks = Vec::new();
    for (server, template) in templates {
        let mut seen = HashSet::new();
        let server_tools: Vec<_> = available
            .iter()
            .filter(|tool| tool.prompt.as_ref().is_some_and(|p| p.server == server))
            .filter(|tool| seen.insert(tool.name.as_str()))
            .copied()
            .collect();
        let context: BTreeMap<String, Value> = BTreeMap::from([
            ("tools".into(), Value::from(Serde(tools))),
            ("server_tools".into(), Value::from(Serde(&server_tools))),
            ("bash_tools".into(), Value::from(Serde(&bash_tools))),
        ]);
        let rendered = env
            .render_str(template, context)
            .with_context(|| format!("Instructions template for tool server '{server}'"))?;
        if !rendered.trim().is_empty() {
            blocks.push(rendered.trim().to_owned());
        }
    }
    Ok(blocks.join("\n\n"))
}

fn server_templates<'a>(tools: &[&'a ToolDeclaration]) -> Result<BTreeMap<&'a str, &'a str>> {
    let mut templates = BTreeMap::new();
    for prompt in tools
        .iter()
        .filter_map(|tool| tool.prompt.as_ref())
        .filter(|prompt| !prompt.template.is_empty())
    {
        ensure!(
            !prompt.server.is_empty(),
            "Instructions template must specify a tool server identity"
        );
        if let Some(previous) = templates.insert(prompt.server.as_str(), prompt.template.as_str()) {
            ensure!(
                previous == prompt.template,
                "Inconsistent instructions for tool server '{}'",
                prompt.server
            );
        }
    }
    Ok(templates)
}

/// Clone the selected declarations for the model, retaining canonical help.
pub fn model_tools(tools: &[ToolDeclaration]) -> Vec<ToolDeclaration> {
    tools
        .iter()
        .cloned()
        .map(|mut tool| {
            if let Some(prompt) = &tool.prompt {
                if let Some(description) = &prompt.model_description {
                    tool.description.clone_from(description);
                }
                if prompt.compact_parameters {
                    let mut schema = tool.parameters.as_value().clone();
                    strip_descriptions(&mut schema);
                    tool.parameters = crate::tool::JsonSchema::new(schema);
                }
            }
            tool
        })
        .collect()
}

/// Visit schema positions only: a property named `description`, or prose in a
/// default/const/enum value, is data and must survive compact presentation.
fn strip_descriptions(schema: &mut Json) {
    let _ = <&mut Schema>::try_from(schema)
        .map(|schema| RemoveDescriptionAnnotations.transform(schema));
}

struct RemoveDescriptionAnnotations;

impl Transform for RemoveDescriptionAnnotations {
    fn transform(&mut self, schema: &mut Schema) {
        let _ = schema
            .as_object_mut()
            .map(|object| object.remove("description"));
        transform_subschemas(self, schema);
        strip_extra_descriptions(schema);
    }
}

/// Schemars visits tuple items and older drafts, but does not visit these
/// additional schema positions. Dependency arrays are property-name data.
fn strip_extra_descriptions(schema: &mut Schema) {
    schema
        .as_object_mut()
        .into_iter()
        .flatten()
        .filter(|(key, _)| {
            ["unevaluatedItems", "unevaluatedProperties", "contentSchema"].contains(&key.as_str())
        })
        .for_each(|(_, child)| strip_descriptions(child));
    schema
        .as_object_mut()
        .into_iter()
        .flatten()
        .filter(|(key, _)| ["dependentSchemas", "dependencies"].contains(&key.as_str()))
        .flat_map(|(_, children)| children.as_object_mut().into_iter().flatten())
        .for_each(|(_, child)| strip_descriptions(child));
}

#[cfg(test)]
mod tests;
