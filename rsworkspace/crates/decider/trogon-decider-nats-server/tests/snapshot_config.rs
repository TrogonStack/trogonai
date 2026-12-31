//! Snapshot cadence is a deployment setting shared by the host's modules.

use clap::Parser as _;
use trogon_decider_nats_server::constants::{ENV_DECIDER_MODULES, ENV_DECIDER_SNAPSHOT_EVERY_EVENTS};
use trogon_decider_nats_server::{Args, ConfigError, base_config};
use trogon_decider_runtime::SnapshotCadence;
use trogon_std::FixedArgs;
use trogon_std::env::InMemoryEnv;

#[test]
fn the_host_can_change_or_disable_snapshot_writes_without_rebuilding_the_module()
-> Result<(), Box<dyn std::error::Error>> {
    let env = InMemoryEnv::new();
    env.set(ENV_DECIDER_MODULES, "scheduler.schedules@0.1.0");
    env.set(ENV_DECIDER_SNAPSHOT_EVERY_EVENTS, "19");
    let (from_env, _) = base_config(&FixedArgs(Args::try_parse_from(["host"])?), &env)?;
    assert_eq!(from_env.snapshot_cadence, SnapshotCadence::every_events(19));

    let args = Args::try_parse_from(["host", "--snapshot-every-events", "0"])?;
    let (from_flag, _) = base_config(&FixedArgs(args), &env)?;
    assert_eq!(from_flag.snapshot_cadence, SnapshotCadence::Never);
    Ok(())
}

#[test]
fn an_invalid_snapshot_interval_stops_startup() -> Result<(), clap::Error> {
    let env = InMemoryEnv::new();
    env.set(ENV_DECIDER_MODULES, "scheduler.schedules@0.1.0");
    env.set(ENV_DECIDER_SNAPSHOT_EVERY_EVENTS, "-1");
    let args = Args::try_parse_from(["host"])?;
    assert!(matches!(
        base_config(&FixedArgs(args), &env),
        Err(ConfigError::NotANumber {
            name: ENV_DECIDER_SNAPSHOT_EVERY_EVENTS,
            ..
        })
    ));
    Ok(())
}
