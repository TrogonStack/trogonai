import type { LedgerEvent } from '../../event-ledger';

type Tone = 'neutral' | 'positive' | 'warning' | 'negative';
type Description = { title: string; detail: string; tone: Tone };

function describe(title: string, detail: string, tone: Tone = 'neutral'): Description {
  return { title, detail, tone };
}

const events: Record<string, Description> = {
  ConnectionReserved: describe(
    'Connection setup started',
    'The gateway created a pending connection for this account.',
  ),
  ConnectionActivated: describe('Account connected', 'The gateway can now use this account.', 'positive'),
  ConnectionReconnected: describe('Account reconnected', 'The gateway can use this account again.', 'positive'),
  ConnectionHealthReasonRaised: describe(
    'Connection issue detected',
    'A health check found a problem with the account.',
    'warning',
  ),
  ConnectionHealthReasonCleared: describe(
    'Connection issue resolved',
    'A previously reported problem cleared.',
    'positive',
  ),
  ConnectionSuspended: describe('Connection paused', 'The gateway paused requests through this account.', 'warning'),
  ConnectionResumed: describe('Connection resumed', 'The gateway can send requests again.', 'positive'),
  ConnectionMetadataUpdated: describe('Account details updated', 'The saved information about the connection changed.'),
  CredentialBindingsReplaced: describe(
    'Account credentials changed',
    'The connection now uses a different set of credentials.',
  ),
  ConnectorUpgraded: describe('Connector updated', 'The connection now uses a newer version of the connector.'),
  McpResourceMetadataRecorded: describe(
    'Resource details saved',
    'The gateway recorded information about the MCP resource.',
  ),
  ProviderRevocationRecorded: describe(
    'Access removal recorded',
    'The gateway recorded that the provider withdrew access.',
    'warning',
  ),
  ConnectionRevoked: describe('Account disconnected', 'The gateway can no longer use this connection.', 'warning'),
  ProviderRevokeOutcomeRecorded: describe(
    'Access removal reviewed',
    'The gateway recorded the result of the removal request.',
  ),
  CleanupObligationRecorded: describe(
    'Cleanup pending',
    'The gateway still has data to clean up for this connection.',
    'warning',
  ),
  CleanupObligationDischarged: describe(
    'Cleanup completed',
    'The gateway finished a pending cleanup task.',
    'positive',
  ),
  ProviderAccountProfileErased: describe('Profile removed', 'The gateway deleted the saved account profile.'),
  ConnectionAborted: describe('Connection setup stopped', 'The account did not finish connecting.', 'warning'),
  ProviderAppReserved: describe('App setup started', 'The gateway started registering the app with the provider.'),
  ProviderAppActivated: describe('App ready', 'The provider app is available for sign-in.', 'positive'),
  ProviderAppRegistrationFailed: describe(
    'App registration failed',
    'The gateway could not register the provider app.',
    'negative',
  ),
  ProviderAppDiscoveryRecorded: describe(
    'Provider settings saved',
    'The gateway recorded the provider’s sign-in settings.',
  ),
  ProviderAppDisabled: describe('App disabled', 'The gateway paused use of the provider app.', 'warning'),
  ProviderAppEnabled: describe('App enabled', 'The gateway can use the provider app again.', 'positive'),
  ProviderAppDegraded: describe('App issue detected', 'Some provider app features may be unavailable.', 'warning'),
  ProviderAppRecovered: describe('App recovered', 'The provider app returned to normal.', 'positive'),
  ProviderAppCredentialRotated: describe(
    'App credentials updated',
    'The gateway replaced the app’s sign-in credentials.',
  ),
  ProviderAppRevoked: describe('App access removed', 'The gateway can no longer use this provider app.', 'warning'),
  ProviderAppCleanupRecorded: describe('App cleanup recorded', 'The gateway saved the result of the cleanup task.'),
  ConnectorReleasePublished: describe('Connector version published', 'A new connector version is available.'),
  ConnectorReleaseDeprecated: describe(
    'Connector update recommended',
    'The current connector version is being phased out.',
    'warning',
  ),
  ConnectorReleaseBlocked: describe(
    'Connector version blocked',
    'The gateway can no longer use this version.',
    'negative',
  ),

  ProviderAccountHeld: describe(
    'Account reserved',
    'The gateway reserved this provider account while it checks the connection.',
  ),
  ProviderAccountBound: describe(
    'Account linked',
    'The gateway linked this provider account to this connection.',
    'positive',
  ),
  ProviderAccountReleased: describe('Account released', 'This connection no longer holds the provider account.'),
  ProvisionedAccountHeld: describe('Account reserved', 'The gateway reserved this provider account during setup.'),
  EgressPermissionInitialized: describe(
    'Provider destination approved',
    'The gateway can contact the configured provider address.',
  ),
  EgressPermissionSet: describe('Provider destination updated', 'The rules for contacting the provider changed.'),
  EgressPermissionCleared: describe(
    'Provider destination removed',
    'The gateway no longer has permission to contact the provider.',
    'warning',
  ),
  ConnectionPermissionInitialized: describe(
    'Connection policy created',
    'The policy defines which actions the gateway may request for this account.',
  ),
  ConnectionPermissionSet: describe('Connection policy updated', 'The rules for using this account changed.'),
  ConnectionPermissionCleared: describe(
    'Connection permission removed',
    'The gateway can no longer use this permission for this account.',
    'warning',
  ),
  ConnectionGrantPrepared: describe('Access prepared', 'The gateway set up temporary permission for this action.'),
  ConnectionGrantActivated: describe('Access granted', 'The gateway can now perform this action.', 'positive'),
  ConnectionGrantExpired: describe('Access expired', 'Temporary permission for this action ended.', 'warning'),
  ConnectionGrantRevoked: describe('Access removed', 'The gateway lost permission for this action.', 'warning'),

  InvocationClaimed: describe('Request picked up', 'The gateway took charge of sending this request.'),
  ConnectionUseAccepted: describe('Request approved', 'This request passed the connection’s permission checks.'),
  AcceptanceRecorded: describe('Approval recorded', 'The gateway saved the permission check for this request.'),
  SendIntent: describe('Preparing to send', 'The gateway prepared to contact the provider.'),
  OwnerFenced: describe(
    'Request handler changed',
    'The previous handler can no longer act on this request.',
    'warning',
  ),

  ExecutorRegistrationIssued: describe(
    'Gateway authorized',
    'The gateway can request credentials for this account.',
    'positive',
  ),
  ExecutorRegistrationWithdrawn: describe(
    'Gateway authorization removed',
    'The gateway can no longer request these credentials.',
    'warning',
  ),
  CredentialEstablished: describe(
    'Credentials saved',
    'The secure store saved the account’s sign-in credentials.',
    'positive',
  ),
  CredentialMaterialRotated: describe('Credentials replaced', 'The secure store replaced the previous credentials.'),
  CredentialBundleStaged: describe('New credentials received', 'The secure store held the credentials for review.'),
  CredentialStagePromotionProtected: describe(
    'Credential update reserved',
    'The secure store reserved this update for the connection.',
  ),
  CredentialStagePromoted: describe(
    'New credentials activated',
    'The connection can now use the saved credentials.',
    'positive',
  ),
  CredentialStageDiscarded: describe(
    'Pending credentials discarded',
    'The secure store removed the pending credentials.',
  ),
  CredentialTokenSetPromoted: describe('Sign-in updated', 'The new sign-in tokens are ready to use.', 'positive'),
  CredentialRefreshDispatched: describe(
    'Sign-in refresh started',
    'The gateway prepared to renew the account’s sign-in tokens.',
  ),
  CredentialRefreshCommitted: describe(
    'Sign-in refreshed',
    'The gateway saved the renewed sign-in tokens.',
    'positive',
  ),
  CredentialRefreshRejected: describe(
    'Sign-in refresh failed',
    'The gateway could not renew the account’s sign-in.',
    'negative',
  ),
  CredentialRefreshOutcomeUnknown: describe(
    'Sign-in refresh unconfirmed',
    'The gateway could not confirm whether the refresh worked.',
    'warning',
  ),
  CredentialInvalidated: describe(
    'Credentials no longer valid',
    'The gateway stopped using these credentials.',
    'negative',
  ),
  CredentialResealed: describe(
    'Credentials protected again',
    'The secure store updated the encryption on the saved credentials.',
  ),
  CredentialRevoked: describe('Credentials revoked', 'The gateway can no longer use these credentials.', 'warning'),
  CredentialMaterialDestroyed: describe('Credentials deleted', 'The secure store removed the saved credentials.'),
  CredentialCleanupDebtRecorded: describe(
    'Credential cleanup pending',
    'The secure store still has cleanup work to finish.',
    'warning',
  ),

  AcquisitionAccepted: describe(
    'Credential request accepted',
    'The gateway received permission to request credentials.',
  ),
  ModelAcquisitionAccepted: describe(
    'Credential request accepted',
    'The gateway can request credentials for this action.',
  ),
  AcquisitionDispatched: describe(
    'Credential check queued',
    'The gateway prepared to ask the secure store for access.',
  ),
  AcquisitionOutcomeUnknown: describe(
    'Credential check unconfirmed',
    'The gateway could not confirm the result from the secure store.',
    'warning',
  ),
  AcquisitionSucceeded: describe(
    'Credentials ready',
    'The gateway confirmed the credentials are available for this request.',
    'positive',
  ),
  AcquisitionFailed: describe(
    'Credentials unavailable',
    'The gateway could not get credentials for this request.',
    'negative',
  ),
  AcquisitionReplyReserved: describe(
    'Secure delivery prepared',
    'The gateway prepared a one-time reply for this request.',
  ),
  AcquisitionReplyPublished: describe('Secure reply sent', 'The credential service sent its reply to the gateway.'),
  AcquisitionReplyWithheld: describe(
    'Secure reply withheld',
    'The credential service stopped delivery before sending the reply.',
    'warning',
  ),
  AcquisitionReplyOutcomeUnknown: describe(
    'Delivery unconfirmed',
    'The credential service could not confirm whether it sent the reply.',
    'warning',
  ),
  CustodyOperationClaimed: describe(
    'Credential check started',
    'The secure store began checking access for this request.',
  ),
  CustodyRefreshLinked: describe('Sign-in refresh linked', 'This credential check depends on a sign-in refresh.'),
  CustodyConsumptiveExchangeReserved: describe(
    'Credential exchange prepared',
    'The secure store prepared a one-time exchange with the provider.',
  ),
  CustodyOutcomeUnknown: describe(
    'Credential result unknown',
    'The secure store could not confirm the result.',
    'warning',
  ),
  CustodySucceeded: describe('Credentials verified', 'The secure store confirmed access for this request.', 'positive'),
  CustodyFailed: describe(
    'Credential check failed',
    'The secure store could not provide access for this request.',
    'negative',
  ),
};

const failures: Record<string, Description> = {
  not_sent: describe('Request stopped', 'The gateway did not send the request to the provider.', 'warning'),
  grant_mismatch: describe(
    'Permission mismatch',
    'The access granted to the gateway did not cover this request.',
    'negative',
  ),
  not_permitted: describe('Request denied', 'The connection does not allow this action.', 'negative'),
  connection_unavailable: describe('Connection unavailable', 'The gateway could not use this account.', 'negative'),
  connection_superseded: describe('Connection replaced', 'This request used an older connection.', 'warning'),
  release_blocked: describe('Connector blocked', 'The gateway cannot use this connector version.', 'negative'),
  input_rejected: describe('Request rejected', 'The request did not pass the gateway’s input checks.', 'negative'),
  provider_rate_limited: describe(
    'Request limit reached',
    'This request hit a limit on the connection or provider.',
    'warning',
  ),
  provider_authentication_rejected: describe(
    'Sign-in rejected',
    'The provider declined the credentials for this request.',
    'negative',
  ),
  provider_insufficient_scope: describe(
    'More access needed',
    'The provider requires additional permission for this action.',
    'negative',
  ),
  provider_unavailable: describe('Provider unavailable', 'The provider could not handle this request.', 'negative'),
  response_too_large: describe('Reply too large', 'The reply exceeded the gateway’s size limit.', 'negative'),
  provider_outcome_unknown: describe(
    'Result unknown',
    'The gateway could not confirm whether the provider handled this request.',
    'warning',
  ),
  audit_unavailable: describe(
    'Activity log unavailable',
    'The gateway could not record the required access check.',
    'negative',
  ),
  internal_connection_failure: describe(
    'Connection failed',
    'The gateway encountered an error while using this account.',
    'negative',
  ),
  projection_stale: describe(
    'Account status out of date',
    'The gateway could not verify the current account status.',
    'warning',
  ),
  request_replayed: describe(
    'Repeat request detected',
    'The gateway recognized this request from an earlier attempt.',
    'warning',
  ),
  unsupported_restriction: describe(
    'Access rule unsupported',
    'The gateway could not enforce a required access rule.',
    'negative',
  ),
  credential_response_rejected: describe(
    'Credential reply blocked',
    'The reply failed the gateway’s credential safety checks.',
    'negative',
  ),
  provider_response_rejected: describe(
    'Reply blocked',
    'The provider replied, but the gateway could not safely forward it.',
    'negative',
  ),
};

function requestResult({ event, outcome, httpStatus, operation }: LedgerEvent): Description {
  if (outcome && Object.hasOwn(failures, outcome)) return failures[outcome];
  if (event === 'ConnectionUseDenied')
    return describe('Request denied', 'The gateway refused this request.', 'negative');
  if (httpStatus === 429) return describe('Provider limit reached', 'The provider is limiting requests.', 'warning');
  if (httpStatus === 401) return failures.provider_authentication_rejected;
  if (httpStatus === 403) return describe('Access denied', 'The provider refused access to this resource.', 'negative');
  if (httpStatus && httpStatus >= 500)
    return describe('Provider error', 'The provider returned a server error.', 'negative');
  if (httpStatus && httpStatus >= 400)
    return describe('Request rejected', 'The provider declined this request.', 'negative');
  if (outcome !== 'completed') return failures.provider_outcome_unknown;
  if (!httpStatus) return describe('Request closed', 'The gateway recorded the end of the request.');
  if (httpStatus >= 300)
    return describe('Provider replied', 'The provider returned a redirect or cache response.', 'warning');
  if (operation === 'responses')
    return describe('Provider replied', 'Check Request traces to see how the prompt finished.');
  return describe('Provider replied', 'The gateway received a response from the provider.');
}

const removals: Record<string, Description> = {
  confirmed: describe('Access removal confirmed', 'The provider confirmed that it removed access.', 'positive'),
  unsupported: describe('Access removal unsupported', 'The provider does not support automatic removal.', 'warning'),
  rejected: describe('Access removal rejected', 'The provider declined the request to remove access.', 'negative'),
  unavailable: describe('Access removal unavailable', 'The provider could not process the removal request.', 'warning'),
};

export function describeEvent(entry: LedgerEvent): Description {
  switch (entry.event) {
    case 'AcquisitionAccepted':
    case 'ModelAcquisitionAccepted':
      return entry.outcome === 'replacement'
        ? describe(
            'Checking access again',
            'The provider rejected access. The gateway requested a fresh model list to check the connection.',
          )
        : events[entry.event];
    case 'ConnectionGrantRenewed': {
      const access = { responses: 'model requests', models: 'the model list', key: 'key verification' };
      const action = entry.operation ? access[entry.operation] : 'this action';
      return describe('Access renewed', 'The gateway extended access to ' + action + '.', 'positive');
    }
    case 'ConnectionUseDenied':
    case 'ConnectionUseCompleted':
    case 'InvocationTerminal':
      return requestResult(entry);
    case 'CredentialProviderRevokeSettled':
      return entry.outcome && Object.hasOwn(removals, entry.outcome)
        ? removals[entry.outcome]
        : describe('Access removal unconfirmed', 'The provider’s response is unknown.', 'warning');
    default:
      return Object.hasOwn(events, entry.event)
        ? events[entry.event]
        : describe('Unrecognized event', 'The gateway recorded an event the Console cannot yet explain.', 'warning');
  }
}
