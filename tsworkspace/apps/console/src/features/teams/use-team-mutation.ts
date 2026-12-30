import { Code, ConnectError } from '@connectrpc/connect';
import { onlineManager, useMutation, type MutationFunction, type UseMutationOptions } from '@tanstack/react-query';

type TeamMutationOptions<TData, TVariables> = Omit<
  UseMutationOptions<TData, Error, TVariables>,
  'mutationFn' | 'networkMode' | 'retry'
> & {
  mutationFn: MutationFunction<TData, TVariables>;
};

// A paused mutation can outlive the Team or signed-in person that submitted it.
// Run the connectivity check immediately and require an explicit retry.
export function useTeamMutation<TData, TVariables>(options: TeamMutationOptions<TData, TVariables>) {
  return useMutation<TData, Error, TVariables>({
    ...options,
    networkMode: 'always',
    retry: false,
    mutationFn: (variables, context) => {
      if (!onlineManager.isOnline()) throw new ConnectError('Team command is unavailable.', Code.Unavailable);
      return options.mutationFn(variables, context);
    },
  });
}
