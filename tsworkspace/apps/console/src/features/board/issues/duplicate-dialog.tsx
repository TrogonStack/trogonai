import { useState } from 'react';

import { FaultAlert } from '@/components/fault-alert';
import { TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

/** Moving an issue to a Duplicate step needs the canonical issue, given by number or id. */
export function DuplicateDialog({
  open,
  issueLabel,
  pending,
  error,
  onCancel,
  onConfirm,
}: {
  open: boolean;
  issueLabel: string;
  pending: boolean;
  error: unknown;
  onCancel: () => void;
  onConfirm: (canonical: string) => void;
}) {
  const [canonical, setCanonical] = useState('');
  return (
    <Dialog open={open} onOpenChange={(next) => !next && onCancel()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Mark as duplicate</DialogTitle>
          <DialogDescription>{issueLabel} will close as a duplicate of another issue.</DialogDescription>
        </DialogHeader>
        <TextField
          id="canonical"
          label="Canonical issue"
          hint="Issue number or ID"
          value={canonical}
          onChange={setCanonical}
        />
        {error ? <FaultAlert error={error} /> : null}
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onCancel}>
            Cancel
          </Button>
          <Button
            type="button"
            disabled={!canonical.trim() || pending}
            onClick={() => onConfirm(canonical.trim().replace(/^#/, ''))}
          >
            Mark as duplicate
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
