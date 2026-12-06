use std::io::ErrorKind;

use testcontainers_modules::testcontainers::{
    bollard::errors::Error as DockerError,
    core::{
        error::{ClientError, ExecError, TestcontainersError, WaitContainerError},
        logs::WaitLogError,
    },
};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfiguredFixtureStartupStageError {
    #[error("Docker client initialization (HTTP {0:?})")]
    ClientInitialization(Option<u16>),
    #[error("Docker client configuration")]
    ClientConfiguration,
    #[error("Docker host configuration")]
    DockerHost,
    #[error("Docker image pull (HTTP {0:?})")]
    ImagePull(Option<u16>),
    #[error("Docker image build (HTTP {0:?})")]
    ImageBuild(Option<u16>),
    #[error("Docker port mapping")]
    PortMapping,
    #[error("Docker container list (HTTP {0:?})")]
    ContainerList(Option<u16>),
    #[error("Docker container create (HTTP {0:?})")]
    ContainerCreate(Option<u16>),
    #[error("Docker container start (HTTP {0:?})")]
    ContainerStart(Option<u16>),
    #[error("Docker container inspect (HTTP {0:?})")]
    ContainerInspect(Option<u16>),
    #[error("Docker container upload (HTTP {0:?})")]
    ContainerUpload(Option<u16>),
    #[error("Docker copy preparation")]
    CopyPreparation,
    #[error("Docker client operation")]
    ClientOperation,
    #[error("readiness log ended")]
    ReadinessLogEnded,
    #[error("readiness log I/O ({0:?})")]
    ReadinessLogIo(ErrorKind),
    #[error("readiness state unavailable")]
    ReadinessStateUnavailable,
    #[error("readiness healthcheck unavailable")]
    ReadinessHealthcheckUnavailable,
    #[error("readiness unhealthy")]
    ReadinessUnhealthy,
    #[error("readiness timeout")]
    ReadinessTimeout,
    #[error("readiness exit code (expected {expected}, actual {actual:?})")]
    ReadinessExitCode { expected: i64, actual: Option<i64> },
    #[error("container port unavailable")]
    PortUnavailable,
    #[error("container information unavailable")]
    InformationUnavailable,
    #[error("container exec exit code (expected {expected}, actual {actual})")]
    ExecExitCode { expected: i64, actual: i64 },
    #[error("container exec log ended")]
    ExecLogEnded,
    #[error("container exec log I/O ({0:?})")]
    ExecLogIo(ErrorKind),
    #[error("startup I/O ({0:?})")]
    Io(ErrorKind),
    #[error("other startup operation")]
    Other,
}

fn docker_status(error: &DockerError) -> Option<u16> {
    match error {
        DockerError::DockerResponseServerError { status_code, .. } => Some(*status_code),
        _ => None,
    }
}

impl From<&TestcontainersError> for ConfiguredFixtureStartupStageError {
    fn from(error: &TestcontainersError) -> Self {
        match error {
            TestcontainersError::Client(error) => match error {
                ClientError::Init(error) => Self::ClientInitialization(docker_status(error)),
                ClientError::Configuration(_) => Self::ClientConfiguration,
                ClientError::InvalidDockerHost(_) => Self::DockerHost,
                ClientError::PullImage { err, .. } => Self::ImagePull(docker_status(err)),
                ClientError::BuildImage { err, .. } => Self::ImageBuild(docker_status(err)),
                ClientError::PortMapping(_) => Self::PortMapping,
                ClientError::ListContainers(error) => Self::ContainerList(docker_status(error)),
                ClientError::CreateContainer(error) => Self::ContainerCreate(docker_status(error)),
                ClientError::StartContainer(error) => Self::ContainerStart(docker_status(error)),
                ClientError::InspectContainer(error) => Self::ContainerInspect(docker_status(error)),
                ClientError::UploadToContainerError(error) => Self::ContainerUpload(docker_status(error)),
                ClientError::CopyToContainerError(_) => Self::CopyPreparation,
                _ => Self::ClientOperation,
            },
            TestcontainersError::WaitContainer(error) => match error {
                WaitContainerError::WaitLog(WaitLogError::EndOfStream(_)) => Self::ReadinessLogEnded,
                WaitContainerError::WaitLog(WaitLogError::Io(error)) => Self::ReadinessLogIo(error.kind()),
                WaitContainerError::StateUnavailable => Self::ReadinessStateUnavailable,
                WaitContainerError::HealthCheckNotConfigured(_) => Self::ReadinessHealthcheckUnavailable,
                WaitContainerError::Unhealthy => Self::ReadinessUnhealthy,
                WaitContainerError::StartupTimeout => Self::ReadinessTimeout,
                WaitContainerError::UnexpectedExitCode { expected, actual } => Self::ReadinessExitCode {
                    expected: *expected,
                    actual: *actual,
                },
            },
            TestcontainersError::PortNotExposed { .. } => Self::PortUnavailable,
            TestcontainersError::MissingInfo(_) => Self::InformationUnavailable,
            TestcontainersError::Exec(ExecError::ExitCodeMismatch { expected, actual }) => Self::ExecExitCode {
                expected: *expected,
                actual: *actual,
            },
            TestcontainersError::Exec(ExecError::WaitLog(WaitLogError::EndOfStream(_))) => Self::ExecLogEnded,
            TestcontainersError::Exec(ExecError::WaitLog(WaitLogError::Io(error))) => Self::ExecLogIo(error.kind()),
            TestcontainersError::Io(error) => Self::Io(error.kind()),
            TestcontainersError::Other(_) => Self::Other,
        }
    }
}
