import type { FieldDef, FieldValues, TypeDef } from './fields';
import { fieldValue } from './model';

/** Where a catalog keeps the value of each definition: shared fields by id, board fields by name. */
type KeyOf = (def: FieldDef) => string;

const unavailable = (id: string) => `${id} (unavailable)`;

/**
 * Keeps the values a draft starts with editable when the destination catalog does not list them,
 * such as a clone prepared for a board or channel without the source's fields. A chosen option
 * the definition lacks stays a choice, and a field the catalog lacks gets a control of the kind
 * its value has. Single choices need no help: their control already offers an unavailable one.
 */
export function withUnlisted(defs: readonly FieldDef[], values: FieldValues, keyOf: KeyOf, typeId = ''): FieldDef[] {
  const listed = defs.map((def) => {
    const chosen = fieldValue(values[keyOf(def)]);
    if (def.kind !== 'multiSelect' || !Array.isArray(chosen)) return def;
    const missing = chosen.filter((id) => !def.options.some((option) => option.id === id));
    if (missing.length === 0) return def;
    return { ...def, options: [...def.options, ...missing.map((id) => ({ id, name: unavailable(id) }))] };
  });
  const known = new Set(defs.map(keyOf));
  const unknown = Object.entries(values).flatMap(([key, field]): FieldDef[] => {
    const kind = field.value.case;
    if (known.has(key) || kind === undefined) return [];
    const chosen = fieldValue(field);
    const options = kind === 'multiSelect' && Array.isArray(chosen) ? chosen : [];
    const def: FieldDef = {
      id: key,
      name: key,
      description: 'Not defined at the destination.',
      kind,
      options: options.map((id) => ({ id, name: unavailable(id) })),
      retired: false,
      // Shown beside the draft's own type rather than folded away under more fields.
      pinnedTypeIds: typeId ? [typeId] : [],
      pinUntyped: true,
    };
    return [def];
  });
  return [...listed, ...unknown];
}

/** Keeps a shared type the destination does not define selectable. */
export function withUnlistedType(types: readonly TypeDef[], typeId: string): TypeDef[] {
  return !typeId || types.some((type) => type.id === typeId)
    ? [...types]
    : [...types, { id: typeId, name: unavailable(typeId), retired: false }];
}
