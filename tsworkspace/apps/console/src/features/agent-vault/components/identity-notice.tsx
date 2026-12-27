import { UserRoundCheckIcon, UserRoundXIcon } from 'lucide-react';

import { isAgentVaultFault } from '../domain/faults';
import { useIdentityQuery } from '../queries';

/**
 * Who the Agent Vault acts as. The signed-in person owns the vault the screen
 * shows; when nobody is signed in the service refuses every request, and this
 * says so instead of leaving a bare failure. Any other failure to tell who is
 * signed in is left to the screens' own error alerts.
 */
export function IdentityNotice() {
  const identity = useIdentityQuery();
  if (identity.data) {
    return (
      <p className="text-muted-foreground flex items-center gap-2 text-[13px]" data-testid="agent-vault-identity">
        <UserRoundCheckIcon className="size-4" aria-hidden="true" />
        <span>
          Signed in as <span className="text-foreground font-medium">{identity.data.principalId}</span>
          {identity.data.source === 'local-override' ? ' (local development override)' : null}
        </span>
      </p>
    );
  }
  if (isAgentVaultFault(identity.error) && identity.error.reason === 'SIGNED_OUT') {
    return (
      <p
        role="status"
        className="border-border bg-card flex items-center gap-2 rounded-lg border p-3 text-[13px]"
        data-testid="agent-vault-signed-out"
      >
        <UserRoundXIcon className="text-muted-foreground size-4" aria-hidden="true" />
        <span>You are signed out. Sign in to the Console to see and use your Agent Vault.</span>
      </p>
    );
  }
  return null;
}
