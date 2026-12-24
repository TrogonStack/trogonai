//! Offering a component's tool to the model in a shape the component was not
//! written for.

use trogonai_harness_contracts::ToolError;
use trogonai_harness_tooling::argument_mapping::ArgumentMapping;
use trogonai_harness_tooling::host_tool_runtime::HostToolDefinition;
use trogonai_harness_types::ToolName;

use super::ComponentToolError;

/// How a component's tool is offered to the model: under a name, description,
/// argument schema, and argument shape other than the ones the component
/// describes.
///
/// The component still runs as the tool it describes, and a call reaches it in
/// the shape it takes. Everything that decides what a call may do stays the
/// component's own: its risk, permission target, approval, execution policy,
/// declared file change, guidance, and how its calls are shown.
#[derive(Debug, Clone)]
pub struct ToolPresentation {
    name: ToolName,
    description: String,
    input_schema: serde_json::Value,
    arguments: ArgumentMapping,
}

impl ToolPresentation {
    /// Offers a tool as `name`, told `description` and taking arguments that
    /// match `input_schema`, each passed to the component under the same name.
    #[must_use]
    pub fn new(name: ToolName, description: impl Into<String>, input_schema: serde_json::Value) -> Self {
        Self {
            name,
            description: description.into(),
            input_schema,
            arguments: ArgumentMapping::default(),
        }
    }

    /// Passes the offered arguments to the component through `arguments`.
    #[must_use]
    pub fn mapping(mut self, arguments: ArgumentMapping) -> Self {
        self.arguments = arguments;
        self
    }

    /// The name the model calls the tool by.
    #[must_use]
    pub const fn name(&self) -> &ToolName {
        &self.name
    }

    /// `definition`, which the component named `component` describes, as the
    /// model is offered it.
    pub(super) fn present(&self, component: &str, definition: &mut HostToolDefinition) {
        let declared = declared_arguments(&definition.spec.input_schema);
        definition.spec.name = self.name.clone();
        definition.spec.description.clone_from(&self.description);
        definition.spec.input_schema = self.input_schema.clone();
        let arguments = self.arguments.clone().standing_in_for(component);
        definition.arguments = match declared {
            Some((own, required)) => arguments.declaring(own, required),
            None => arguments,
        };
    }
}

/// The argument names a component's schema declares, and the ones it requires.
///
/// `None` when the schema names no properties, in which case the mapping has
/// no basis for refusing an argument.
fn declared_arguments(schema: &serde_json::Value) -> Option<(Vec<String>, Vec<String>)> {
    let own = schema
        .get("properties")?
        .as_object()?
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let required = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .map(|required| {
            required
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some((own, required))
}

/// The presentations a set of tool components is offered under, each kept
/// with the name of the tool its component describes.
#[derive(Debug, Clone, Default)]
pub struct ToolPresentations {
    presented: Vec<(String, ToolPresentation)>,
}

impl ToolPresentations {
    /// Offers the tool a component describes as `component` as `presentation`
    /// instead.
    ///
    /// # Errors
    ///
    /// Returns [`ComponentToolError::PresentedTwice`] when `component` already
    /// has a presentation.
    pub fn presenting(
        mut self,
        component: impl Into<String>,
        presentation: ToolPresentation,
    ) -> Result<Self, ComponentToolError> {
        let component = component.into();
        if self.of(&component).is_some() {
            return Err(ComponentToolError::PresentedTwice(component));
        }
        self.presented.push((component, presentation));
        Ok(self)
    }

    /// Each component tool that has a presentation, by the name its component
    /// describes.
    pub(super) fn components(&self) -> impl Iterator<Item = &str> {
        self.presented.iter().map(|(component, _)| component.as_str())
    }

    /// The presentation for `component`, if it has one.
    pub(super) fn get(&self, component: &str) -> Option<&ToolPresentation> {
        self.of(component)
    }

    /// How the executor tells which component a call runs and how to speak of
    /// what it answers.
    pub(super) fn names(&self) -> PresentedNames {
        PresentedNames(
            self.presented
                .iter()
                .map(|(component, presentation)| PresentedName {
                    offered: presentation.name.clone(),
                    component: component.clone(),
                    arguments: presentation.arguments.clone().standing_in_for(component.as_str()),
                })
                .collect(),
        )
    }

    fn of(&self, component: &str) -> Option<&ToolPresentation> {
        self.presented
            .iter()
            .find(|(presented, _)| presented == component)
            .map(|(_, presentation)| presentation)
    }
}

/// The tools offered under a presentation, by the name the model calls each
/// one and the name its component describes.
#[derive(Clone, Debug, Default)]
pub(super) struct PresentedNames(Vec<PresentedName>);

#[derive(Clone, Debug)]
struct PresentedName {
    offered: ToolName,
    component: String,
    arguments: ArgumentMapping,
}

impl PresentedNames {
    /// The name of the component tool a call to `name` runs.
    ///
    /// `None` for the component's own name when a presentation offers it
    /// under another: the model was never offered that name.
    pub(super) fn component_of<'a>(&'a self, name: &'a ToolName) -> Option<&'a str> {
        if let Some(presented) = self.offered(name) {
            return Some(&presented.component);
        }
        if self.0.iter().any(|presented| presented.component == name.as_str()) {
            return None;
        }
        Some(name.as_str())
    }

    /// `error`, answered for a call to `name`, in the names the model was
    /// offered.
    pub(super) fn offered_error(&self, name: &ToolName, error: ToolError) -> ToolError {
        match self.offered(name) {
            Some(presented) => presented.arguments.offered_error(error, name.as_str()),
            None => error,
        }
    }

    fn offered(&self, name: &ToolName) -> Option<&PresentedName> {
        self.0.iter().find(|presented| presented.offered == *name)
    }
}
