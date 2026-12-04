import { Link } from '@tanstack/react-router';
import { ArrowUpRightIcon, ChevronDownIcon, PlusIcon, SearchIcon, XIcon } from 'lucide-react';
import { useId, useRef, useState, type KeyboardEvent } from 'react';

import { ProviderAvatar } from '@/components/provider-avatar';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';

import { endpointHost } from '../domain/view';
import { defaultProviderPresets, type Preset } from '../forms/presets';

function endpointHint(preset: Preset): string {
  if (preset.setupHint) return preset.setupHint;
  return preset.values.baseUrl ? endpointHost(preset.values.baseUrl) : 'Configure your deployment endpoint';
}

export function AddProviderMenu({
  label = 'Add provider',
  align = 'end',
  size = 'lg',
}: {
  label?: string;
  align?: 'start' | 'end';
  size?: 'sm' | 'default' | 'lg';
}) {
  const [open, setOpen] = useState(false);
  const [search, setSearch] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const descriptionId = useId();
  const needle = search.trim().toLowerCase();
  const visible = defaultProviderPresets.filter((preset) =>
    [preset.label, preset.values.providerId, endpointHint(preset)].join(' ').toLowerCase().includes(needle),
  );

  const changeOpen = (next: boolean) => {
    setOpen(next);
    if (!next) setSearch('');
  };

  const moveFocus = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    const links = Array.from(event.currentTarget.querySelectorAll<HTMLAnchorElement>('a'));
    const index = links.indexOf(document.activeElement as HTMLAnchorElement);
    if (index < 0) return;
    event.preventDefault();
    links[(index + (event.key === 'ArrowDown' ? 1 : -1) + links.length) % links.length]?.focus();
  };

  return (
    <Popover open={open} onOpenChange={changeOpen}>
      <PopoverTrigger render={<Button type="button" size={size} />}>
        <PlusIcon data-icon="inline-start" />
        {label}
        <ChevronDownIcon data-icon="inline-end" />
      </PopoverTrigger>
      <PopoverContent
        align={align}
        aria-labelledby={titleId}
        aria-describedby={descriptionId}
        initialFocus={input}
        className="flex w-[min(24rem,calc(100vw-2rem))] flex-col"
      >
        <div className="border-border flex flex-col gap-3 border-b p-4">
          <div className="flex flex-col gap-1">
            <h2 id={titleId} className="text-sm font-semibold">
              Choose a provider
            </h2>
            <p id={descriptionId} className="text-muted-foreground text-xs">
              Start with a preset, then configure your connection.
            </p>
          </div>
          <div className="relative">
            <SearchIcon
              aria-hidden="true"
              className="text-muted-foreground pointer-events-none absolute top-2.5 left-2.5 size-4"
            />
            <Input
              ref={input}
              aria-label="Search provider presets"
              placeholder="Search providers..."
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'ArrowDown') {
                  event.preventDefault();
                  list.current?.querySelector<HTMLAnchorElement>('a')?.focus();
                }
              }}
              className="h-9 pr-9 pl-9"
            />
            {search ? (
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label="Clear provider search"
                className="absolute top-1 right-1"
                onClick={() => {
                  setSearch('');
                  input.current?.focus();
                }}
              >
                <XIcon />
              </Button>
            ) : null}
          </div>
        </div>
        <div ref={list} onKeyDown={moveFocus} className="flex min-h-0 flex-col">
          <div
            aria-label="Provider presets"
            role="group"
            className="flex max-h-80 min-h-0 flex-col overflow-y-auto p-1.5"
          >
            {visible.length ? (
              visible.map((preset) => (
                <Link
                  key={preset.key}
                  to="/providers/new"
                  search={{ preset: preset.key }}
                  onClick={() => changeOpen(false)}
                  className="hover:bg-accent focus-visible:bg-accent focus-visible:ring-ring/70 flex items-center gap-3 rounded-md p-2.5 outline-none focus-visible:ring-2 focus-visible:ring-inset"
                >
                  <ProviderAvatar providerId={preset.values.providerId ?? preset.key} name={preset.label} />
                  <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                    <span className="text-[13px] font-medium">{preset.label}</span>
                    <span className="text-muted-foreground truncate text-xs">{endpointHint(preset)}</span>
                  </span>
                  <ArrowUpRightIcon aria-hidden="true" className="text-muted-foreground size-3.5 shrink-0" />
                </Link>
              ))
            ) : (
              <div role="status" className="flex flex-col items-center gap-2 px-4 py-7 text-center">
                <span className="text-sm font-medium">No presets found</span>
                <p className="text-muted-foreground max-w-64 text-xs">
                  Try another name, or configure a custom provider below.
                </p>
                <Button
                  type="button"
                  variant="link"
                  size="sm"
                  onClick={() => {
                    setSearch('');
                    input.current?.focus();
                  }}
                >
                  Clear search
                </Button>
              </div>
            )}
          </div>
          <div className="border-border shrink-0 border-t p-1.5">
            <Link
              to="/providers/new"
              search={{}}
              onClick={() => changeOpen(false)}
              className="hover:bg-accent focus-visible:bg-accent focus-visible:ring-ring/70 flex items-center gap-3 rounded-md p-2.5 outline-none focus-visible:ring-2 focus-visible:ring-inset"
            >
              <span className="border-border flex size-8 shrink-0 items-center justify-center rounded-md border">
                <PlusIcon aria-hidden="true" className="size-4" />
              </span>
              <span className="flex flex-col gap-0.5">
                <span className="text-[13px] font-medium">Custom Provider</span>
                <span className="text-muted-foreground text-xs">Configure an endpoint from scratch</span>
              </span>
            </Link>
          </div>
        </div>
      </PopoverContent>
    </Popover>
  );
}
