//! Signing in, and the secrets it comes back with.
//!
//! Nothing here reads a file, opens a socket, or asks a person anything. What is
//! stored where, when a token is refreshed, and how a person is told to visit a
//! URL all belong to the layers above, which is why the whole protocol compiles
//! for `wasm32-unknown-unknown` and can be tested without a network.

#![forbid(unsafe_code)]

pub mod api_key;
pub mod api_key_save;
pub mod auth_transition;
pub mod browser_callback;
pub mod chatgpt_oauth;
pub mod configured_credentials;
mod credential_failure;
mod credential_preparation;
mod credential_types;
pub mod credentials;
pub mod entry;
pub mod failure;
mod form;
pub mod grok_oauth;
pub mod logout;
pub mod oauth;
mod oauth_query;
pub mod picker;
pub mod picker_runtime;
pub mod pkce;
pub mod poll;
pub mod provider_catalog;
pub mod provider_picker_catalog;
pub mod request_path;
pub mod runtime;
pub mod secret;
pub mod session;
pub mod session_presence;
pub mod session_store;
pub mod sign_in;
pub mod status;
mod store_types;
mod subscription_session;
mod subscription_session_store;
pub mod team_picker;
pub mod teams;
pub mod transport;
mod workers;

pub use api_key::{ApiKeyValidator, ApiKeyVerdict, NoApiKeyValidator};
pub use api_key_save::{SaveOutcome, SaveResult, save_api_key};
pub use auth_transition::{
    AuthReplayDecision, AuthReplayFacts, LogoutFacts, ProviderSwitchDecision, ProviderSwitchFacts,
    ProviderSwitchIntent, SignInCompletionAction, decide_auth_replay, decide_logout_provider, decide_provider_switch,
    logout_fallback_providers, provider_work_busy, sign_in_completion,
};
pub use browser_callback::{
    CallbackOutcome, ParsedRequest, RequestError, RequestKind, parse_request, render_callback_response,
    render_preflight_response,
};
pub use chatgpt_oauth::{
    BROWSER_CALLBACK_PORTS as CHATGPT_BROWSER_CALLBACK_PORTS, BROWSER_LOGIN_TIMEOUT as CHATGPT_BROWSER_LOGIN_TIMEOUT,
    BROWSER_SCOPE as CHATGPT_BROWSER_SCOPE, CLIENT_ID as CHATGPT_CLIENT_ID, ChatGptBrowserCallback,
    ChatGptCallbackError, ClassifiedCallback, ISSUER_URL as CHATGPT_ISSUER_URL, TOKEN_URL as CHATGPT_TOKEN_URL,
    build_browser_authorization_url as build_chatgpt_browser_authorization_url, classify_chatgpt_browser_callback,
    exchange_chatgpt_authorization_code, extract_account_id, parse_chatgpt_browser_callback,
};
pub use credential_failure::{
    CredentialFailure, CredentialFailureEpisode, CredentialFailureReason, RecordCredentialFailureOptions,
    classify_credential_failure,
};
pub use credential_preparation::{
    CredentialPreparationError, ProviderCredentialSelection, preparation_error, preparation_failure_notice,
    preparation_failure_text, preparation_failure_text_for_error, prepare_resolved_credential, requested_source,
};
pub use credentials::{
    API_KEY_VARIABLE, AuthMode, AuthModeError, CatalogAccess, CatalogAuthority, CatalogPublicOnly,
    CatalogPublicOnlyReason, CredentialError, CredentialResolver, HOST_MANAGED_AUTH_MESSAGE, LoadFailure, LoadMode,
    MISSING_CHATGPT_CREDENTIAL_MESSAGE, MISSING_CHATGPT_INTERACTIVE_CREDENTIAL_MESSAGE, MISSING_CREDENTIAL_MESSAGE,
    MISSING_GROK_CREDENTIAL_MESSAGE, MISSING_GROK_INTERACTIVE_CREDENTIAL_MESSAGE,
    MISSING_INTERACTIVE_CREDENTIAL_MESSAGE, OIDC_TOKEN_VARIABLE, Resolution, STORED_KEY_BACKEND_LABEL,
    SelectedCredential, StoredKeyReadStatus, TrogonaiLoginReadStatus, UNREADABLE_STORE_MESSAGE,
    catalog_access_after_refresh_failure, catalog_access_at, catalog_access_for_credential,
    catalog_access_for_credential_and_account, missing_credential_message, source_label, source_refreshable,
};
pub use entry::{
    ApiKeyEntry, Keystroke, MAX_API_KEY_ENTRY_BYTES, MAX_API_KEY_MASK_GLYPHS, MAX_MANUAL_CODE_BYTES,
    MAX_MANUAL_CODE_MASK_GLYPHS, ManualCodeEntry,
};
pub use failure::{CredentialRefreshMode, FailureReason, FailureSnapshot};
pub use grok_oauth::{
    BROWSER_LOGIN_TIMEOUT as GROK_BROWSER_LOGIN_TIMEOUT, BROWSER_SCOPE as GROK_BROWSER_SCOPE,
    CLIENT_ID as GROK_CLIENT_ID, GrokBrowserCallback, GrokCallbackError, GrokLogoutResult,
    ISSUER_URL as GROK_ISSUER_URL, REVOKE_URL as GROK_REVOKE_URL, TOKEN_URL as GROK_TOKEN_URL,
    USERINFO_URL as GROK_USERINFO_URL, build_browser_authorization_url as build_grok_browser_authorization_url,
    classify_grok_browser_callback, exchange_grok_authorization_code, fetch_account_id as fetch_grok_account_id,
    logout as grok_logout, parse_grok_browser_callback,
};
pub use logout::{SessionNotDeletedError, logout};
pub use oauth::{
    DEFAULT_SCOPE, DeviceAuthorization, Metadata, OAuthError, PollResult, TokenSet, TokenTypeHint, discover,
    expiry_timestamp, missing_granted_scope, parse_device_authorization, parse_metadata, parse_token_set,
    poll_device_token, refresh_token, request_device_authorization, revoke_token,
};
pub use picker::{
    AcquisitionAction, CREDENTIAL_SOURCE_ORDER, Choice, GatewayTeamStatus, MAX_TEAM_QUERY_BYTES, PickerStage,
    PickerView, SourceSet, TeamQuery, View, connection_choice_at, connection_choice_count, gateway_source_at,
    gateway_source_count,
};
pub use picker_runtime::{PickerMove, PickerParent, PickerRuntime};
pub use pkce::{PkcePair, generate_pkce, pkce_challenge, random_url_safe_secret};
pub use poll::{
    BrowserPrompt, BrowserRequest, DevicePoll, POLL_REQUEST_TIMEOUT, PollError, PollSchedule, PollSeams, PollStep,
    WAITING_MESSAGE, WAITING_MESSAGE_WITH_BROWSER, browser_open_is_offered, poll_for_token, poll_token_step,
};
pub use request_path::{request_path_credential_verified_recently, skip_redundant_request_path_reload};
pub use runtime::{AuthRuntime, CredentialDirectory, GatewayCredential, SelectionError, SourceInventoryProbe};
pub use secret::SecretBytes;
pub use session::{
    CLIENT_ID_VARIABLE, DEFAULT_CLIENT_ID, E2E_ISSUER_VARIABLE, E2eOverrideError, ISSUER, MAX_AUTH_FILE_BYTES,
    SCHEMA_VERSION, Session, SessionError, configured_client_id, configured_issuer_url, is_loopback_e2e_issuer,
    issuer_url, refresh_deadline, validate_e2e_endpoint,
};
pub use session_presence::{
    StorageErrorSource, StorageOperationError, profile_file, require_writable_in_dir, require_writable_profile_file,
    storage_error,
};
pub use session_store::{DeleteOutcome, MUTATION_LOCK_WAIT, SessionMutation, SessionStore, StoreError};
pub use sign_in::{GrantError, PrepareError, PreparedLogin, SignIn, SignInError, SignInSnapshot, SignInState, Team};
pub use status::{AuthStatus, MISSING_SOURCE_LABEL, MissingHelpSurface};
pub use subscription_session::SubscriptionSession;
pub use subscription_session_store::SubscriptionSessionStore;
pub use team_picker::{TeamCursor, TeamPickerKey, TeamPress, escape_sequence_complete};
pub use teams::{
    LogoutResult, MalformedTeamsError, REMOTE_REVOCATION_WARNING, SelectedTeam, TEAM_ANSWER_RETRY,
    TEAM_QUESTION_HEADING, TEAM_QUESTION_NOTICE, TEAMS_ENDPOINT, TeamAnswer, TeamChangeError, TeamChoice,
    TeamSelection, TeamValidationResult, TeamValidator, TeamsError, ValidateAndSelectTeamError, default_team_index,
    fetch_teams, parse_teams, team_answer, team_choice, validate_and_select_team,
};
pub use transport::{
    Authorization, Disposition, Method, NoOAuthTransport, OAuthTransport, Request, Response, TransportError,
};
pub use workers::{
    AuthWorkers, InventoryRefreshAction, InventoryRefreshDestination, InventoryRefreshResult, InventoryRefreshStart,
    PreparedCatalog, PreparedCatalogEntry, PromptCredentialRefreshPoll, PromptCredentialRefreshStart,
    ProviderPreparationInput, ProviderPreparationIntent, ProviderPreparationResult, ProviderPreparationStart,
    SourceInventory, detect_source_inventory,
};
