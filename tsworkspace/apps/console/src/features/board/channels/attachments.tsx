import type { board } from '@trogonai/proto';
import { XIcon } from 'lucide-react';
import { useEffect, useRef, useState, type ClipboardEvent } from 'react';

import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';

import { boardRestPath, useBoardRest } from '../rest';
import { failure, useNotify } from './notice';
import { usePageHidden } from './page-lifecycle';

// Board accepts attachments from 1 byte to 4 MB, and at most 10 on one message.
export const attachmentLimit = 4 * 1024 * 1024;
export const attachmentCount = 10;
const previewTypes = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/avif',
  'video/mp4',
  'video/webm',
]);

export interface ComposerFiles {
  files: readonly File[];
  add: (incoming: Iterable<File>) => void;
  remove: (file: File) => void;
  clear: () => void;
  // Uploads every file not uploaded yet, one at a time, and returns the IDs in order. A retry after a
  // failed write reuses the IDs that already uploaded, so a lost receipt never uploads a file twice.
  upload: () => Promise<string[]>;
  // The IDs of the files already uploaded, or `undefined` while any file still needs an upload.
  uploadedIds: () => string[] | undefined;
}

export function useComposerFiles(boardId: string): ComposerFiles {
  const rest = useBoardRest();
  const notify = useNotify();
  const [files, setFiles] = useState<readonly File[]>([]);
  const uploaded = useRef(new WeakMap<File, string>());
  const current = useRef(files);
  current.current = files;
  return {
    files,
    add: (incoming) => {
      const next = [...current.current];
      for (const file of incoming) {
        if (!file.size || file.size > attachmentLimit) {
          notify(`${file.name} must be between 1 byte and 4 MB.`, true);
          continue;
        }
        if (next.length === attachmentCount) {
          notify(`A message can include up to ${attachmentCount} attachments.`, true);
          break;
        }
        next.push(file);
      }
      current.current = next;
      setFiles(next);
    },
    remove: (file) => {
      current.current = current.current.filter((entry) => entry !== file);
      setFiles(current.current);
    },
    clear: () => {
      current.current = [];
      setFiles([]);
    },
    upload: async () => {
      const ids: string[] = [];
      for (const file of current.current) {
        let id = uploaded.current.get(file);
        if (!id) {
          const response = await rest(boardRestPath(boardId, 'attachments'), {
            body: file,
            headers: {
              'Content-Type': file.type || 'application/octet-stream',
              'X-Board-Filename': encodeURIComponent(file.name),
            },
          });
          const body = (await response.json()) as { attachment?: { id?: unknown } };
          if (typeof body.attachment?.id !== 'string') throw new Error('Board did not return the attachment ID.');
          id = body.attachment.id;
          uploaded.current.set(file, id);
        }
        ids.push(id);
      }
      return ids;
    },
    uploadedIds: () => {
      const ids = current.current.map((file) => uploaded.current.get(file));
      return ids.every((id) => id !== undefined) ? ids : undefined;
    },
  };
}

// Files pasted into a composer are attached like picked files; pasted text is left alone.
export function pasteFiles(files: ComposerFiles, disabled: boolean) {
  return (event: ClipboardEvent) => {
    const pasted = event.clipboardData?.files;
    if (!pasted?.length) return;
    event.preventDefault();
    if (!disabled) files.add(Array.from(pasted));
  };
}

export function AttachmentPicker({
  idPrefix,
  files,
  disabled,
}: {
  idPrefix: string;
  files: ComposerFiles;
  disabled: boolean;
}) {
  const id = `${idPrefix}-files`;
  return (
    <div className="flex flex-col gap-1">
      <Label htmlFor={id}>Attach files</Label>
      <input
        id={id}
        type="file"
        multiple
        disabled={disabled}
        className="text-[13px]"
        onChange={(event) => {
          files.add(Array.from(event.target.files ?? []));
          event.target.value = '';
        }}
      />
      {files.files.length > 0 ? (
        <ul aria-label="Files to attach" className="flex flex-col gap-1 text-[13px]">
          {files.files.map((file, index) => (
            <li key={`${index}:${file.name}`} className="flex items-center gap-2">
              <span>{file.name}</span>
              <Button
                type="button"
                size="icon-xs"
                variant="ghost"
                aria-label={`Remove ${file.name}`}
                disabled={disabled}
                onClick={() => {
                  files.remove(file);
                  document.getElementById(id)?.focus();
                }}
              >
                <XIcon aria-hidden="true" />
              </Button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

async function attachmentBlob(
  rest: ReturnType<typeof useBoardRest>,
  boardId: string,
  attachmentId: string,
  signal?: AbortSignal,
) {
  const response = await rest(boardRestPath(boardId, 'attachments', attachmentId), { signal });
  return response.blob();
}

// Images and video show inline only when Board served the media type the message declares; anything
// else is download-only, so a file never renders as a type it was not uploaded as.
function AttachmentPreview({ boardId, file }: { boardId: string; file: board.MessageAttachment }) {
  const rest = useBoardRest();
  const hidden = usePageHidden();
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    // A hidden page revokes its previews; a page shown again from the back/forward cache loads them again.
    if (hidden) return;
    const controller = new AbortController();
    let created: string | undefined;
    attachmentBlob(rest, boardId, file.id, controller.signal)
      .then((blob) => {
        if (controller.signal.aborted || blob.type !== file.mediaType) return;
        created = URL.createObjectURL(blob);
        setUrl(created);
      })
      .catch(() => undefined);
    return () => {
      controller.abort();
      if (created) URL.revokeObjectURL(created);
      setUrl(undefined);
    };
  }, [rest, boardId, file.id, file.mediaType, hidden]);
  if (!url) return null;
  return file.mediaType.startsWith('image/') ? (
    <img src={url} alt={file.name} className="max-h-64 max-w-full rounded-md" />
  ) : (
    <video src={url} controls preload="metadata" aria-label={file.name} className="max-h-64 max-w-full rounded-md" />
  );
}

export function MessageAttachments({
  boardId,
  attachments,
}: {
  boardId: string;
  attachments: readonly board.MessageAttachment[];
}) {
  const rest = useBoardRest();
  const notify = useNotify();
  const download = async (file: board.MessageAttachment) => {
    try {
      const url = URL.createObjectURL(await attachmentBlob(rest, boardId, file.id));
      const link = document.createElement('a');
      link.href = url;
      link.download = file.name;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
    } catch (error) {
      notify(failure(error), true);
    }
  };
  return (
    <ul aria-label="Attachments" className="flex flex-col gap-2 text-xs">
      {attachments.map((file) => (
        <li key={file.id} className="flex flex-col items-start gap-1">
          {previewTypes.has(file.mediaType) ? <AttachmentPreview boardId={boardId} file={file} /> : null}
          <Button
            type="button"
            size="xs"
            variant="outline"
            aria-label={`Download ${file.name}`}
            onClick={() => void download(file)}
          >
            {file.name}
          </Button>
        </li>
      ))}
    </ul>
  );
}
