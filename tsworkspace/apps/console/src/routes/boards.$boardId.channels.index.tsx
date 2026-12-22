import { createFileRoute, useNavigate } from '@tanstack/react-router';

import { ChannelInspector } from '@/features/board/channels/channel-inspector';
import { parseChannelsSearch, type ChannelsSearch } from '@/features/board/channels/search';

export const Route = createFileRoute('/boards/$boardId/channels/')({
  validateSearch: (search: Record<string, unknown>): ChannelsSearch => parseChannelsSearch(search),
  component: ChannelsRoute,
});

function ChannelsRoute() {
  const { boardId } = Route.useParams();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  return (
    <ChannelInspector
      boardId={boardId}
      search={search}
      onSearch={(next, options) => void navigate({ search: () => next, replace: options?.replace })}
    />
  );
}
