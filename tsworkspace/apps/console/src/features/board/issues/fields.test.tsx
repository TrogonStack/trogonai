import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';

import { TenantFields, type FieldDef, type TypeDef } from './fields';
import { singleField, textField } from './model';
import { defId, optId, issue } from './test-support';

const field = (id: string, name: string, rest: Partial<FieldDef> = {}): FieldDef => ({
  id,
  name,
  description: '',
  kind: 'text',
  options: [],
  retired: false,
  pinnedTypeIds: [],
  pinUntyped: false,
  ...rest,
});

const types: TypeDef[] = [
  { id: defId.defect, name: 'Bug', retired: false },
  { id: defId.task, name: 'Task', retired: false },
];

const fields = [
  field(defId.severity, 'Severity', { pinnedTypeIds: [defId.defect] }),
  field(defId.estimate, 'Estimate', { pinnedTypeIds: [defId.task] }),
  field(defId.owner, 'Owner'),
];

const outside = (name: string) => screen.getByLabelText(name).closest('details') === null;

describe('TenantFields', () => {
  it('keeps the server pins and the fields an issue holds in view until the type changes', async () => {
    const saved = issue(1n, 'One', {
      tenantTypeId: defId.defect,
      pinnedTenantFieldIds: [defId.estimate],
      tenantFields: { [defId.owner]: textField('platform') },
    });
    const { rerender } = render(
      <TenantFields
        issue={saved}
        types={types}
        fields={fields}
        typeId={defId.defect}
        onType={vi.fn()}
        values={saved.tenantFields}
        onField={vi.fn()}
      />,
    );
    expect(outside('Estimate')).toBe(true);
    expect(outside('Owner')).toBe(true);
    expect(outside('Severity')).toBe(false);
    rerender(
      <TenantFields
        issue={saved}
        types={types}
        fields={fields}
        typeId={defId.task}
        onType={vi.fn()}
        values={saved.tenantFields}
        onField={vi.fn()}
      />,
    );
    expect(outside('Estimate')).toBe(true);
    expect(outside('Owner')).toBe(true);
    expect(outside('Severity')).toBe(false);
  });

  it('pins by the chosen type for a new issue', () => {
    render(
      <TenantFields
        types={types}
        fields={fields}
        typeId={defId.defect}
        onType={vi.fn()}
        values={{}}
        onField={vi.fn()}
      />,
    );
    expect(outside('Severity')).toBe(true);
    expect(outside('Estimate')).toBe(false);
  });

  it('names a stored type and option the definitions no longer list', async () => {
    const onType = vi.fn();
    const saved = issue(1n, 'One', {
      tenantTypeId: defId.incident,
      tenantTypeName: 'Incident',
      tenantFields: { [defId.area]: singleField(optId.unavailable) },
      tenantOptionNames: { [defId.area]: 'Legacy area' },
    });
    const area = field(defId.area, 'Area', { kind: 'singleSelect', options: [{ id: optId.ui, name: 'UI' }] });
    render(
      <TenantFields
        issue={saved}
        types={types}
        fields={[area]}
        typeId={defId.incident}
        onType={onType}
        values={saved.tenantFields}
        onField={vi.fn()}
      />,
    );
    const type = screen.getByLabelText('Shared issue type');
    expect(type).toHaveValue(defId.incident);
    expect(within(type).getByRole('option', { name: 'Incident (unavailable)' })).toBeInTheDocument();
    const select = screen.getByLabelText('Area');
    expect(select).toHaveValue(optId.unavailable);
    expect(within(select).getByRole('option', { name: 'Legacy area (unavailable)' })).toBeInTheDocument();
    await userEvent.selectOptions(type, 'Bug');
    expect(onType).toHaveBeenCalledWith(defId.defect);
  });
});
