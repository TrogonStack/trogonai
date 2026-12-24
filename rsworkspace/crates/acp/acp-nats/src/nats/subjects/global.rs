//! Client -> agent, not scoped to a session. Core NATS request/reply, except
//! [`ExtNotifySubject`], which is a plain publish.

use super::{AcpPrefix, AcpStream, StreamAssignment};
use crate::ext_method_name::ExtMethodName;

subjects! {
    InitializeSubject() = "{}.v1.global.agent.initialize", Some(AcpStream::Global);
    AuthenticateSubject() = "{}.v1.global.agent.authenticate", Some(AcpStream::Global);
    LogoutSubject() = "{}.v1.global.agent.logout", Some(AcpStream::Global);
    AuthStatusSubject() = "{}.v1.global.agent.auth.status", None;
    QuotaStatusSubject() = "{}.v1.global.agent.quota.status", None;
    SessionNewSubject() = "{}.v1.global.agent.session.new", Some(AcpStream::Global);
    SessionListSubject() = "{}.v1.global.agent.session.list", None;
    SessionOptionsSubject() = "{}.v1.global.agent.session.options", None;
    ProvidersListSubject() = "{}.v1.global.agent.providers.list", None;
    ProvidersSetSubject() = "{}.v1.global.agent.providers.set", None;
    ProvidersDisableSubject() = "{}.v1.global.agent.providers.disable", None;
    ExtSubject(method: ExtMethodName) = "{}.v1.global.agent.ext.{}", Some(AcpStream::GlobalExt);
    ExtNotifySubject(method: ExtMethodName) = "{}.v1.global.agent.ext.{}", Some(AcpStream::GlobalExt);
}
