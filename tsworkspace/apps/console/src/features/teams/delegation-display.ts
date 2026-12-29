import { Code } from '@connectrpc/connect';

export { formatExpiry, grantExpired, useGrantExpired } from './role-grant-display';

export function delegationFailure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to operator delegation for this team.';
    case Code.NotFound:
      return 'No delegation policy found for that Agent revision.';
    case Code.InvalidArgument:
      return 'Check the selected Agent revision and delegation terms.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This delegation policy changed. Load it again before trying again.';
    case Code.DataLoss:
      return 'The delegation response could not be verified.';
    default:
      return 'Operator delegation is unavailable. Try again.';
  }
}
