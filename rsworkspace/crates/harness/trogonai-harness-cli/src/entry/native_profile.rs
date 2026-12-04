//! Profile-free reads before credential and session composition.

use trogonai_harness_config::{ConfigPaths, SettingsLoader, Store, StoreHost};
use trogonai_harness_mcp::config_runtime::{ChoiceLoadInput, load_transport_runtime as load_runtime};
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::health_snapshot::list_servers_and_tools;

use super::Machine;

pub(super) struct OfflineOutput {
    pub(super) stdout: String,
    pub(super) stderr: String,
}

pub(super) fn absent_mcp_read(machine: &Machine, args: &[String]) -> Result<Option<OfflineOutput>, String> {
    let exact = args.iter().map(String::as_str).collect::<Vec<_>>();
    if exact != ["mcp", "list"] && exact != ["mcp", "path"] {
        return Ok(None);
    }
    let profile = trogonai_harness_host::selected_profile(machine.environment.as_ref())
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "no profile is selected".to_owned())?;
    let actual_home = trogonai_harness_host::profile_home(machine.environment.as_ref());
    trogonai_harness_host_native::open_profile_parent(&profile, actual_home.as_ref().map(|home| home.as_path()), false)
        .map_err(|error| error.to_string())?;
    if exact == ["mcp", "path"] {
        return Ok(Some(OfflineOutput {
            stdout: format!("{}\n", profile.mcp_config().display()),
            stderr: String::new(),
        }));
    }
    match trogonai_harness_host_native::open_private_dir(profile.root()) {
        Ok(_) => return Ok(None),
        Err(trogonai_harness_host_native::OpenDirError::Host(trogonai_harness_host::HostFailureError::NotFound)) => {}
        Err(error) => return Err(error.to_string()),
    }
    futures_executor::block_on(async {
        let store = Store::read_only_absent(
            profile.root(),
            StoreHost::new(machine.clock.clone(), machine.timer.clone(), machine.entropy.clone()),
        );
        let paths = ConfigPaths::with_profile(
            actual_home.map(trogonai_harness_host::HomeDirectory::into_path_buf),
            profile.clone(),
            &machine.working_directory,
        )
        .map_err(|error| error.to_string())?;
        let detailed = SettingsLoader::new(&paths, machine.files.clone())
            .reading_profile(&store)
            .detailed(machine.environment.as_ref())
            .await
            .map_err(|error| error.to_string())?;
        let mut stderr = String::new();
        for diagnostic in detailed.diagnostics {
            if diagnostic.reports_at_startup() {
                let mut notice = format!(
                    "trogonai-agent: config {}: {}",
                    diagnostic.layer().label(),
                    diagnostic.cause().label()
                );
                diagnostic.write_metadata(&mut notice);
                stderr.push_str(&notice);
                stderr.push('\n');
            }
        }
        let loaded = trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(
            &store,
            &machine.working_directory,
        )
        .await
        .map_err(|error| error.to_string())?;
        let runtime = load_runtime(
            machine.files.as_ref(),
            machine.environment.as_ref(),
            Some(&profile.mcp_config()),
            &machine.working_directory,
            ChoiceLoadInput::Loaded(trogonai_harness_mcp::project_config::ProjectMcpChoiceLoad {
                choices: loaded.choices,
                diagnostics: loaded.diagnostics,
            }),
            Capabilities { form: true, url: true },
        )
        .await
        .map_err(|error| error.to_string())?;
        let stdout = match runtime {
            None => "No MCP servers configured.\n".to_owned(),
            Some(runtime) => {
                for diagnostic in &runtime.workspace_diagnostics {
                    stderr.push_str(&trogonai_harness_mcp::project_config::render_workspace_diagnostic(
                        diagnostic,
                    ));
                    stderr.push('\n');
                }
                let generation = runtime.generation().get();
                let discovery = runtime.discovery;
                let watched = WatchedServer::pair(runtime.servers, Vec::new());
                list_servers_and_tools(
                    &watched,
                    discovery,
                    generation,
                    trogonai_harness_mcp::operation_control::monotonic_millis(machine.clock.as_ref()),
                )
            }
        };
        Ok(Some(OfflineOutput { stdout, stderr }))
    })
}
