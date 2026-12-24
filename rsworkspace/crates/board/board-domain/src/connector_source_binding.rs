use serde::{Deserialize, Serialize};

use crate::{ExternalChannel, channel_path::ChannelPath, principal_id::PrincipalId};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorSourceBinding {
    channel: ChannelPath,
    workload_id: PrincipalId,
    external_channel: ExternalChannel,
}

impl ConnectorSourceBinding {
    pub fn new(channel: ChannelPath, workload_id: PrincipalId, external_channel: ExternalChannel) -> Self {
        Self {
            channel,
            workload_id,
            external_channel,
        }
    }

    pub fn channel(&self) -> &ChannelPath {
        &self.channel
    }

    pub fn workload_id(&self) -> &PrincipalId {
        &self.workload_id
    }

    pub fn key(&self) -> &str {
        self.external_channel.key()
    }

    pub fn external_channel(&self) -> &ExternalChannel {
        &self.external_channel
    }
}
