import { board } from '@trogonai/proto';
import { useMemo, useState, type ReactNode } from 'react';

import { Button } from '@/components/ui/button';

import { frameDocument, previewDocument } from './html-preview';
import { renderMarkdown } from './markdown';
import { useArtifactMedia, type ArtifactRef } from './queries';
import { dataUrl, mediaTypes } from './uploads';
import { webLink } from './web-link';

const isMedia = (file: board.ArtifactMedia) => (mediaTypes as readonly string[]).includes(file.contentType);

function MediaFile({
  artifactRef,
  revision,
  file,
  label,
}: {
  artifactRef: ArtifactRef;
  revision: bigint;
  file: board.ArtifactMedia;
  label: string;
}) {
  const media = useArtifactMedia(artifactRef, revision, file.id);
  if (media.isError) return <>{`Could not load ${file.name}`}</>;
  const src = media.data ? dataUrl(file.contentType, media.data.content) : undefined;
  if (file.contentType.startsWith('video/')) {
    return <video controls aria-label={label || file.name} src={src} className="max-w-full" />;
  }
  return <img alt={label || file.name} src={src} className="max-w-full" />;
}

function findFile(files: readonly board.ArtifactMedia[], reference: string): board.ArtifactMedia | undefined {
  if (reference.startsWith('board-media:'))
    return files.find((file) => file.id === reference.slice('board-media:'.length));
  if (/^[a-z][a-z\d+.-]*:/i.test(reference) || reference.startsWith('/') || reference.includes('\\')) return undefined;
  try {
    const name = decodeURIComponent(reference.split('/').at(-1) ?? '');
    return files.find((file) => file.name === name);
  } catch {
    return undefined;
  }
}

function MarkdownBody({ artifact, artifactRef }: { artifact: board.IssueArtifact; artifactRef: ArtifactRef }) {
  const rendered = useMemo(() => {
    const used = new Set<string>();
    const media = (reference: string, label: string): ReactNode => {
      const file = findFile(artifact.attachments, reference);
      if (!file || !isMedia(file)) return label;
      used.add(file.id);
      return <MediaFile artifactRef={artifactRef} revision={artifact.revision} file={file} label={label} />;
    };
    const nodes = renderMarkdown(artifact.body, media);
    return { nodes, rest: artifact.attachments.filter((file) => !used.has(file.id) && isMedia(file)) };
  }, [artifact, artifactRef]);
  return (
    <article className="artifact-markdown flex flex-col gap-2 text-[13px] [&_a]:underline [&_blockquote]:border-l-2 [&_blockquote]:pl-3 [&_code]:font-mono [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:text-base [&_h2]:font-semibold [&_h3]:font-semibold [&_ol]:list-decimal [&_ol]:pl-5 [&_pre]:overflow-x-auto [&_table]:border-collapse [&_td]:border [&_td]:px-2 [&_th]:border [&_th]:px-2 [&_ul]:list-disc [&_ul]:pl-5">
      {rendered.nodes}
      {rendered.rest.map((file) => (
        <MediaFile key={file.id} artifactRef={artifactRef} revision={artifact.revision} file={file} label={file.name} />
      ))}
    </article>
  );
}

function HtmlBody({ artifact }: { artifact: board.IssueArtifact }) {
  const [rendered, setRendered] = useState<ReturnType<typeof previewDocument>>();
  return (
    <div className="flex flex-col gap-2">
      <div className="flex gap-2">
        <Button type="button" variant="outline" size="sm" disabled={!rendered} onClick={() => setRendered(undefined)}>
          Source
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={Boolean(rendered)}
          onClick={() => setRendered(previewDocument(artifact.body))}
        >
          Preview
        </Button>
      </div>
      <p role="status" className="text-muted-foreground text-xs">
        {rendered?.scripts ? 'Showing HTML controls. This server has script execution disabled.' : ''}
      </p>
      {rendered ? (
        <iframe
          title={`${artifact.name} preview`}
          sandbox=""
          referrerPolicy="no-referrer"
          srcDoc={frameDocument(rendered.markup)}
          className="bg-card border-border min-h-40 w-full rounded-md border"
        />
      ) : (
        <pre className="overflow-x-auto font-mono text-xs whitespace-pre-wrap">{artifact.body}</pre>
      )}
    </div>
  );
}

export function ArtifactPreview({
  artifact,
  artifactRef,
}: {
  artifact: board.IssueArtifact;
  artifactRef: ArtifactRef;
}) {
  switch (artifact.kind) {
    case board.IssueArtifactKind.EMBEDDED_HTML:
      return <HtmlBody key={`${artifact.number}-${artifact.revision}`} artifact={artifact} />;
    case board.IssueArtifactKind.GENERIC:
    case board.IssueArtifactKind.PLAN:
      return <MarkdownBody artifact={artifact} artifactRef={artifactRef} />;
    case board.IssueArtifactKind.LINK: {
      const url = webLink(artifact.body);
      if (url) {
        return (
          <a
            href={url.href}
            target="_blank"
            rel="noopener noreferrer"
            className="text-primary-ink text-[13px] underline"
          >
            {artifact.body}
          </a>
        );
      }
      break;
    }
  }
  return <pre className="overflow-x-auto font-mono text-xs whitespace-pre-wrap">{artifact.body}</pre>;
}
