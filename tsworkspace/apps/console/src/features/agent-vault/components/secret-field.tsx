import { FieldShell, describedBy } from '@/components/field';
import { Input } from '@/components/ui/input';

/**
 * A write-only input. The value lives in the parent form state until submit, and the
 * parent clears it afterwards. Nothing in the vault ever renders a secret back.
 */
export function SecretField({
  id,
  label,
  value,
  onChange,
  error,
  hint,
  placeholder,
  inputMode,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  error?: string | undefined;
  hint?: string | undefined;
  placeholder?: string | undefined;
  inputMode?: 'numeric' | 'text';
}) {
  return (
    <FieldShell id={id} label={label} error={error} hint={hint}>
      <Input
        id={id}
        name={id}
        type="password"
        value={value}
        placeholder={placeholder}
        inputMode={inputMode}
        autoComplete="new-password"
        spellCheck={false}
        aria-invalid={error ? true : undefined}
        aria-describedby={describedBy(id, error, hint)}
        className="h-8 font-mono text-xs md:text-xs"
        onChange={(event) => onChange(event.target.value)}
      />
    </FieldShell>
  );
}
