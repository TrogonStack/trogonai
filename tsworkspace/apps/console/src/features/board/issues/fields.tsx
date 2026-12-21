import { board } from '@trogonai/proto';
import { useId } from 'react';

import { NativeSelect, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';

import { dateField, fieldValue, multiField, numberField, singleField, textField } from './model';

export type FieldKind = 'text' | 'number' | 'date' | 'singleSelect' | 'multiSelect';

export interface FieldOption {
  readonly id: string;
  readonly name: string;
  readonly description?: string;
  readonly color?: string;
  readonly retired?: boolean;
  /** Missing from the reader's catalog, kept so a saved choice stays visible. */
  readonly unavailable?: boolean;
}

/** Names an option the way the Board page did: retired by the server, or missing from the catalog. */
const optionLabel = (option: FieldOption) =>
  option.unavailable ? `${option.name} (unavailable)` : option.retired ? `${option.name} (retired)` : option.name;

export interface FieldDef {
  readonly id: string;
  readonly name: string;
  readonly description: string;
  readonly kind: FieldKind;
  readonly options: readonly FieldOption[];
  readonly retired: boolean;
  readonly pinnedTypeIds: readonly string[];
  readonly pinUntyped: boolean;
}

export interface TypeDef {
  readonly id: string;
  readonly name: string;
  readonly retired: boolean;
}

export function tenantDefinitions(entries: readonly board.TenantIssueDefinition[]): {
  types: TypeDef[];
  fields: FieldDef[];
} {
  const types: TypeDef[] = [];
  const fields: FieldDef[] = [];
  for (const entry of entries) {
    const definition = entry.definition;
    if (definition.case === 'issueType') types.push({ id: entry.id, name: entry.name, retired: entry.retired });
    if (definition.case !== 'field') continue;
    const kind = definition.value.kind;
    if (kind.case === undefined) continue;
    const options =
      kind.case === 'singleSelect' || kind.case === 'multiSelect'
        ? kind.value.options.map((option) => ({ ...option }))
        : [];
    fields.push({
      id: entry.id,
      name: entry.name,
      description: entry.description,
      kind: kind.case,
      options,
      retired: entry.retired,
      pinnedTypeIds: [...definition.value.pinnedTypeIds],
      pinUntyped: definition.value.pinUntyped,
    });
  }
  return { types, fields };
}

/** Board field definitions; an issue holds each value under the field name, not the definition id. */
export function boardFieldDefinitions(entries: readonly board.IssueMetadata[]): FieldDef[] {
  const fields: FieldDef[] = [];
  for (const entry of entries) {
    const definition = entry.definition;
    let kind: FieldKind | undefined;
    let options: FieldOption[] = [];
    switch (definition.case) {
      case 'textField':
        kind = 'text';
        break;
      case 'numberField':
        kind = 'number';
        break;
      case 'dateField':
        kind = 'date';
        break;
      case 'singleSelectField':
      case 'multiSelectField':
        kind = definition.case === 'singleSelectField' ? 'singleSelect' : 'multiSelect';
        options = definition.value.options.map((name) => ({ id: name, name }));
        break;
      default:
        break;
    }
    if (kind) {
      fields.push({
        id: entry.id,
        name: entry.name,
        description: entry.description,
        kind,
        options,
        retired: false,
        pinnedTypeIds: [],
        pinUntyped: true,
      });
    }
  }
  return fields;
}

export type FieldValues = Readonly<Record<string, board.IssueField>>;

interface ControlProps {
  readonly def: FieldDef;
  readonly value: board.IssueField | undefined;
  readonly onChange: (value: board.IssueField | undefined) => void;
  readonly disabled?: boolean;
  /** Name the issue stored for a selected option the definition no longer lists. */
  readonly missingName?: string;
}

export function FieldControl({ def, value, onChange, disabled, missingName }: ControlProps) {
  const id = useId();
  const current = fieldValue(value);
  if (def.kind === 'text' || def.kind === 'number' || def.kind === 'date') {
    return (
      <TextField
        id={id}
        label={def.name}
        hint={def.description || undefined}
        type={def.kind === 'number' ? 'number' : 'text'}
        placeholder={def.kind === 'date' ? 'YYYY-MM-DD' : undefined}
        disabled={disabled}
        value={typeof current === 'string' || typeof current === 'number' ? current : ''}
        onChange={(text) => {
          if (text === '') return onChange(undefined);
          if (def.kind === 'number')
            return onChange(Number.isNaN(Number(text)) ? undefined : numberField(Number(text)));
          onChange(def.kind === 'date' ? dateField(text) : textField(text));
        }}
      />
    );
  }
  const options = def.options.filter((option) => !option.retired || selectedIds(current).includes(option.id));
  if (def.kind === 'singleSelect') {
    const selected = typeof current === 'string' ? current : '';
    const description = def.options.find((option) => option.id === selected)?.description;
    return (
      <div className="flex min-w-0 flex-col gap-1.5">
        <label htmlFor={id} className="text-[13px] font-medium">
          {def.name}
        </label>
        <NativeSelect
          id={id}
          value={selected}
          disabled={disabled}
          options={[
            { value: '', label: 'No selection' },
            ...options.map((option) => ({
              value: option.id,
              label: optionLabel(option),
            })),
            ...(selected && !options.some((option) => option.id === selected)
              ? [{ value: selected, label: `${missingName || selected} (unavailable)` }]
              : []),
          ]}
          onChange={(next) => onChange(next === '' ? undefined : singleField(next))}
        />
        {description ? <p className="text-muted-foreground text-xs">{description}</p> : null}
      </div>
    );
  }
  const selected = selectedIds(current);
  return (
    <fieldset className="flex min-w-0 flex-col gap-1.5">
      <legend className="text-[13px] font-medium">{def.name}</legend>
      <div role="listbox" aria-multiselectable="true" aria-label={def.name} className="flex flex-col gap-1">
        {options.map((option) => (
          <label
            key={option.id}
            role="option"
            aria-selected={selected.includes(option.id)}
            className="flex items-center gap-2 text-[13px]"
          >
            <input
              type="checkbox"
              disabled={disabled || (option.retired && !selected.includes(option.id))}
              checked={selected.includes(option.id)}
              onChange={(event) => {
                const next = event.target.checked
                  ? [...selected, option.id]
                  : selected.filter((item) => item !== option.id);
                onChange(next.length === 0 ? undefined : multiField(next));
              }}
            />
            {optionLabel(option)}
          </label>
        ))}
      </div>
      <Button
        type="button"
        variant="ghost"
        size="xs"
        className="w-fit"
        disabled={disabled || selected.length === 0}
        onClick={() => onChange(undefined)}
      >
        Clear {def.name}
      </Button>
    </fieldset>
  );
}

function selectedIds(value: ReturnType<typeof fieldValue>): string[] {
  if (Array.isArray(value)) return value;
  return typeof value === 'string' ? [value] : [];
}

interface TenantFieldsProps {
  readonly types: readonly TypeDef[];
  readonly fields: readonly FieldDef[];
  readonly typeId: string;
  readonly onType: (typeId: string) => void;
  readonly values: FieldValues;
  readonly onField: (id: string, value: board.IssueField | undefined) => void;
  readonly disabled?: boolean;
  /** The saved issue being edited, whose stored type, pins and option names the form starts from. */
  readonly issue?: board.Issue;
}

/** Adds the multi-select options the issue holds but the catalog no longer lists, under the names projected for the reader. */
function withProjectedOptions(field: FieldDef, issue: board.Issue | undefined, value: board.IssueField | undefined) {
  if (!issue || field.kind !== 'multiSelect') return field;
  const known = new Set(field.options.map((option) => option.id));
  const projected = new Map((issue.tenantSelectedOptions[field.id]?.options ?? []).map((o) => [o.id, o]));
  // Neither kind can be chosen again once cleared; only the server's retired flag earns the retired label.
  const extra: FieldOption[] = selectedIds(fieldValue(value))
    .filter((selected) => !known.has(selected))
    .map((selected) => {
      const option = projected.get(selected);
      return { id: selected, name: option?.name || selected, retired: true, unavailable: !option?.retired };
    });
  return extra.length > 0 ? { ...field, options: [...field.options, ...extra] } : field;
}

/** Shared issue type plus the shared fields, with the fields pinned to the chosen type shown first. */
export function TenantFields({ types, fields, typeId, onType, values, onField, disabled, issue }: TenantFieldsProps) {
  const id = useId();
  const usable = fields
    .filter((field) => !field.retired || values[field.id])
    .map((field) => withProjectedOptions(field, issue, values[field.id]));
  const savedType = issue ? (issue.tenantTypeId ?? '') : undefined;
  // A saved issue keeps the server's pins while its type is unchanged, and a field it already holds stays in view.
  const pinnedField = (field: FieldDef) =>
    issue?.tenantFields[field.id] !== undefined ||
    (typeId === savedType
      ? (issue?.pinnedTenantFieldIds.includes(field.id) ?? false)
      : typeId
        ? field.pinnedTypeIds.includes(typeId)
        : field.pinUntyped);
  const pinned = usable.filter(pinnedField);
  const known = types.some((type) => type.id === typeId);
  const rest = usable.filter((field) => !pinned.includes(field));
  const render = (field: FieldDef) => (
    <FieldControl
      key={field.id}
      def={field}
      value={values[field.id]}
      disabled={disabled}
      onChange={(value) => onField(field.id, value)}
      missingName={issue?.tenantOptionNames[field.id]}
    />
  );
  return (
    <div className="flex flex-col gap-3">
      {types.length > 0 ? (
        <div className="flex flex-col gap-1.5">
          <label htmlFor={id} className="text-[13px] font-medium">
            Shared issue type
          </label>
          <NativeSelect
            id={id}
            value={typeId}
            disabled={disabled}
            options={[
              { value: '', label: 'No shared type' },
              ...types
                .filter((type) => !type.retired || type.id === typeId)
                .map((type) => ({ value: type.id, label: type.name })),
              ...(typeId && !known
                ? [{ value: typeId, label: `${issue?.tenantTypeName || typeId} (unavailable)` }]
                : []),
            ]}
            onChange={onType}
          />
        </div>
      ) : null}
      {pinned.map(render)}
      {rest.length > 0 ? (
        <details>
          <summary className="cursor-pointer text-[13px] font-medium">More fields</summary>
          <div className="mt-2 flex flex-col gap-3">{rest.map(render)}</div>
        </details>
      ) : null}
    </div>
  );
}
