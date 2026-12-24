import type { board } from '@trogonai/proto';
import { useRef, useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { Button } from '@/components/ui/button';

import { permalink } from './permalink';
import { ArtifactPreview } from './preview';
import { useRestoreVersion, useVersion, useVersionList, type ArtifactRef } from './queries';

export function VersionHistory({
  artifactRef,
  artifact,
  revealVersion,
}: {
  artifactRef: ArtifactRef;
  artifact: board.IssueArtifact;
  revealVersion?: bigint;
}) {
  const [open, setOpen] = useState(revealVersion !== undefined);
  const [selected, setSelected] = useState(revealVersion);
  const versions = useVersionList(artifactRef, open);
  const record = useVersion(artifactRef, selected);
  const restore = useRestoreVersion(artifactRef);
  // One idempotency key per version, so retrying the same restore replays instead of repeating it.
  const restoreKeys = useRef(new Map<bigint, string>());
  const restoreKey = (revision: bigint) => {
    const existing = restoreKeys.current.get(revision);
    if (existing) return existing;
    const created = crypto.randomUUID();
    restoreKeys.current.set(revision, created);
    return created;
  };
  const summaries = versions.data?.pages.flatMap((page) => page.versions) ?? [];
  const detail = record.data;
  return (
    <div className="flex flex-col gap-2">
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="w-fit"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        Version history
      </Button>
      {open ? (
        <div className="flex flex-col gap-2">
          {versions.error ? <FaultAlert error={versions.error} title="Could not load versions" /> : null}
          <div className="flex flex-wrap gap-2">
            {summaries.map((version) => (
              <Button
                key={String(version.revision)}
                type="button"
                variant="outline"
                size="sm"
                aria-pressed={selected === version.revision}
                onClick={() => setSelected(version.revision)}
              >
                {`Version ${version.revision} · ${version.name}`}
              </Button>
            ))}
          </div>
          {versions.hasNextPage ? (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="w-fit"
              disabled={versions.isFetchingNextPage}
              onClick={() => void versions.fetchNextPage()}
            >
              More versions
            </Button>
          ) : null}
          {record.error ? <FaultAlert error={record.error} title="Could not load the version" /> : null}
          {detail ? (
            <div className="border-border flex flex-col gap-2 border-t pt-2">
              <p className="text-muted-foreground text-xs">
                {`Version ${detail.revision} · ${detail.updatedBy} · ${new Date(Number(detail.updatedAtMs)).toLocaleString()}`}
              </p>
              <ArtifactPreview artifact={detail} artifactRef={artifactRef} />
              <a
                className="text-primary-ink w-fit text-[13px] underline"
                href={permalink(artifactRef, artifact.number, detail.revision)}
              >
                Version permalink
              </a>
              {detail.revision !== artifact.revision ? (
                <div className="flex flex-col gap-2">
                  {restore.error ? <FaultAlert error={restore.error} title="Could not restore the version" /> : null}
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="w-fit"
                    disabled={restore.isPending}
                    onClick={() =>
                      restore.mutate({
                        artifact,
                        revision: detail.revision,
                        idempotencyKey: restoreKey(detail.revision),
                      })
                    }
                  >
                    Restore this version
                  </Button>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
