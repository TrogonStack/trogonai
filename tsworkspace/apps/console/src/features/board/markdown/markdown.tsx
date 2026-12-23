import { cn } from '@/lib/utils';

import { MarkdownFallback } from './fallback';
import { renderMarkdown, type MediaRenderer } from './render';

// Element styling shared by every Markdown surface; the renderer emits bare elements.
export const markdownClassName =
  'flex flex-col gap-2 text-[13px] break-words [&_a]:text-primary-ink [&_a]:underline [&_blockquote]:border-border [&_blockquote]:border-l-2 [&_blockquote]:pl-3 [&_code]:font-mono [&_h1]:text-lg [&_h1]:font-semibold [&_h2]:text-base [&_h2]:font-semibold [&_h3]:font-semibold [&_h4]:font-semibold [&_ol]:list-decimal [&_ol]:pl-5 [&_pre]:bg-muted [&_pre]:overflow-x-auto [&_pre]:rounded-md [&_pre]:p-3 [&_pre]:text-xs [&_table]:border-collapse [&_td]:border [&_td]:px-2 [&_th]:border [&_th]:px-2 [&_ul]:list-disc [&_ul]:pl-5';

function Rendered({ source, media }: { source: string; media?: MediaRenderer }) {
  return renderMarkdown(source, media);
}

export function Markdown({ source, media, className }: { source: string; media?: MediaRenderer; className?: string }) {
  return (
    <div className={cn(markdownClassName, className)} data-testid="markdown">
      <MarkdownFallback source={source}>
        <Rendered source={source} media={media} />
      </MarkdownFallback>
    </div>
  );
}
