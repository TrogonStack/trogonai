use trogon_sandbox_contract::ProviderKind;
use trogon_sandbox_protocol::{NativeOptionsError, optional_bool, optional_u64, options_for, reject_unknown_keys};

use crate::constants::{MAX_INTERVAL_MINUTES, NATIVE_OPTION_KEYS};
use crate::native_params::NativeParams;

pub(crate) fn native_params(native: Option<&serde_json::Value>) -> Result<NativeParams, NativeOptionsError> {
    let options = options_for(ProviderKind::Daytona, native)?;
    reject_unknown_keys(&options, NATIVE_OPTION_KEYS)?;
    if optional_bool(&options, "public")? == Some(true) {
        return Err(NativeOptionsError::new(
            "Daytona v2 previews are private on this worker",
        ));
    }
    let interval = optional_u64(&options, "auto_stop_interval", 0, MAX_INTERVAL_MINUTES)?;
    Ok(NativeParams {
        auto_stop_interval: interval.and_then(|minutes| u32::try_from(minutes).ok()),
    })
}

#[cfg(test)]
mod tests;
