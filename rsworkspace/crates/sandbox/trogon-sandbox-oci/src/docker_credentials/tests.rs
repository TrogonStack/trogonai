use std::ffi::OsString;
use std::path::PathBuf;

use super::{DockerCredentials, Location, config_path};
use trogon_std::env::InMemoryEnv;

use crate::DockerConfigSource;

#[test]
fn a_missing_config_at_the_default_location_means_no_credentials() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let env = InMemoryEnv::new();
    env.set("HOME", home.path().to_string_lossy());
    let credentials = DockerCredentials::load(&DockerConfigSource::Environment, &env)?;
    assert!(credentials.lookup("reg.example")?.is_none());
    Ok(())
}

#[test]
fn a_missing_config_in_the_docker_config_variable_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let env = InMemoryEnv::new();
    env.set("DOCKER_CONFIG", directory.path().to_string_lossy());
    env.set("HOME", directory.path().to_string_lossy());
    let error = DockerCredentials::load(&DockerConfigSource::Environment, &env).err();
    assert!(matches!(error, Some(crate::OciError::Config(_))), "{error:?}");
    Ok(())
}

#[test]
fn an_empty_docker_config_variable_is_the_default_location() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let env = InMemoryEnv::new();
    env.set("DOCKER_CONFIG", "");
    env.set("HOME", home.path().to_string_lossy());
    assert!(DockerCredentials::load(&DockerConfigSource::Environment, &env).is_ok());
    Ok(())
}

#[test]
fn a_missing_config_in_an_explicit_directory_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let source = DockerConfigSource::Directory(directory.path().join("absent"));
    let error = DockerCredentials::load(&source, &InMemoryEnv::new()).err();
    assert!(matches!(error, Some(crate::OciError::Config(_))), "{error:?}");
    Ok(())
}

#[test]
fn malformed_json_is_an_error() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("config.json"), "not json")?;
    let source = DockerConfigSource::Directory(directory.path().to_path_buf());
    let error = DockerCredentials::load(&source, &InMemoryEnv::new()).err();
    assert!(matches!(error, Some(crate::OciError::Config(_))), "{error:?}");
    Ok(())
}

#[test]
fn an_unreadable_config_is_an_error_even_at_the_default_location() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    std::fs::create_dir_all(home.path().join(".docker").join("config.json"))?;
    let env = InMemoryEnv::new();
    env.set("HOME", home.path().to_string_lossy());
    let error = DockerCredentials::load(&DockerConfigSource::Environment, &env).err();
    assert!(matches!(error, Some(crate::OciError::Io(_))), "{error:?}");
    Ok(())
}

#[test]
fn docker_config_variable_wins_over_home() {
    assert_eq!(
        config_path(Some(OsString::from("/cfg")), Some(OsString::from("/home"))).ok(),
        Some((PathBuf::from("/cfg/config.json"), Location::Configured))
    );
}

#[test]
fn home_is_used_without_a_docker_config_variable() {
    assert_eq!(
        config_path(None, Some(OsString::from("/home"))).ok(),
        Some((PathBuf::from("/home/.docker/config.json"), Location::Default))
    );
}

#[test]
fn without_either_variable_the_config_is_not_searched_for() {
    assert!(matches!(config_path(None, None), Err(crate::OciError::Config(_))));
    let env = InMemoryEnv::new();
    assert!(DockerCredentials::load(&DockerConfigSource::Environment, &env).is_err());
}

#[test]
fn a_malformed_auth_value_is_refused_but_an_empty_entry_is_not() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let write = |body: &str| std::fs::write(directory.path().join("config.json"), body);
    let source = DockerConfigSource::Directory(directory.path().to_path_buf());
    let env = InMemoryEnv::new();

    write(r#"{"auths":{"reg.example":{"auth":"%%%not-base64"}}}"#)?;
    assert!(DockerCredentials::load(&source, &env).is_err());
    write(r#"{"auths":{"reg.example":{"auth":"bm9jb2xvbg=="}}}"#)?;
    assert!(DockerCredentials::load(&source, &env).is_err());
    write(r#"{"auths":{"reg.example":{}, "other.example":{"auth":""}}}"#)?;
    assert!(DockerCredentials::load(&source, &env)?.lookup("reg.example")?.is_none());
    write(r#"{"auths":{"reg.example":{"auth":"dXNlcjpwdw=="}}}"#)?;
    assert!(DockerCredentials::load(&source, &env)?.lookup("reg.example")?.is_some());
    Ok(())
}

fn lookup_with(body: &str, registry: &str) -> Result<bool, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("config.json"), body)?;
    let source = DockerConfigSource::Directory(directory.path().to_path_buf());
    let credentials = DockerCredentials::load(&source, &InMemoryEnv::new())?;
    Ok(credentials.lookup(registry)?.is_some())
}

#[test]
fn a_credential_store_without_an_inline_entry_is_refused_not_anonymous() {
    let error = lookup_with(r#"{"credsStore":"desktop"}"#, "reg.example").err();
    assert!(error.is_some_and(|error| error.to_string().contains("not supported")));
}

#[test]
fn a_credential_helper_for_the_registry_is_refused() {
    let body = r#"{"credHelpers":{"reg.example":"ecr-login"}}"#;
    assert!(lookup_with(body, "reg.example").is_err());
}

#[test]
fn a_helper_for_another_registry_does_not_affect_this_one() -> Result<(), Box<dyn std::error::Error>> {
    let body = r#"{"credHelpers":{"other.example":"ecr-login"}}"#;
    assert!(!lookup_with(body, "reg.example")?);
    Ok(())
}

#[test]
fn an_inline_entry_wins_over_a_credential_store() -> Result<(), Box<dyn std::error::Error>> {
    let body = r#"{"credsStore":"desktop","auths":{"reg.example":{"auth":"dXNlcjpwdw=="}}}"#;
    assert!(lookup_with(body, "reg.example")?);
    Ok(())
}

#[test]
fn an_empty_credential_store_name_means_none_is_configured() -> Result<(), Box<dyn std::error::Error>> {
    assert!(!lookup_with(r#"{"credsStore":""}"#, "reg.example")?);
    Ok(())
}
