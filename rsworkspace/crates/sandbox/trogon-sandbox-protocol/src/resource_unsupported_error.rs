use trogon_sandbox_contract::ResourceRange;

use crate::sized_resource::SizedResource;

/// A lease asked for a machine size outside the range the worker advertises for it.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("{resource} = {requested} is outside what this worker advertises ({})", advertised_text(*.advertised))]
pub struct ResourceUnsupportedError {
    resource: SizedResource,
    requested: u32,
    advertised: Option<ResourceRange>,
}

fn advertised_text(advertised: Option<ResourceRange>) -> String {
    match advertised {
        Some(range) => format!("{}..={}", range.min(), range.max()),
        None => "not advertised".to_owned(),
    }
}

impl ResourceUnsupportedError {
    pub(crate) fn new(resource: SizedResource, requested: u32, advertised: Option<ResourceRange>) -> Self {
        Self {
            resource,
            requested,
            advertised,
        }
    }

    /// The spec field that was refused.
    pub fn resource(&self) -> SizedResource {
        self.resource
    }

    /// The size the spec asked for.
    pub fn requested(&self) -> u32 {
        self.requested
    }

    /// The range the worker advertises for the resource, `None` when it advertises none.
    pub fn advertised(&self) -> Option<ResourceRange> {
        self.advertised
    }
}
