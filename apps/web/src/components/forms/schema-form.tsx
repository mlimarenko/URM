import {
  createElement,
  createContext,
  useContext,
  useEffect,
  useLayoutEffect,
  useInsertionEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type AriaAttributes,
  type ComponentType,
  type ReactNode,
  type ReactElement,
} from 'react';
import { Plus, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { QueryClientContext, useQuery } from '@tanstack/react-query';
import { api } from '@/api';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import {
  isObject,
  formState,
  fieldValue,
  isNullableField,
  normalizedSchema,
  schemaObject,
  supportsSchema,
  resourceReferenceField,
  orderedProperties,
  enumLabels,
  parseFormNumber,
  registryField,
  requiredFieldNames,
  type JsonObject,
} from './schema-model';
import { ResourceReferenceField } from './resource-reference-field';
import { cn } from '@/lib/utils';
import { useText } from '@/i18n/messages';
import { EnumSelect } from './enum-select';
import { humanizeFieldTitle } from '@/lib/field-titles';
import { FormValuesContext } from './form-values-context';
import { SessionContext } from '@/hooks/use-session';

const AuthoringDraftContext = createContext<{
  registerInvalid?: (() => () => void) | undefined;
} | null>(null);
import { applyComputedDefaults } from './field-compute';
import {
  PersonPickerField,
  AccountPickerField,
  GroupPickerField,
  GrantPickerField,
  DateTimePickerField,
  SourcePickerField,
  type GroupSelectionOrigin,
} from './entity-pickers';
import { accountLoginLabel, humanText } from '@/lib/account-label';

export type FormRuntimeState = Record<string, GroupSelectionOrigin>;
interface ReferenceLabel {
  id: string;
  label: string;
  kind: string;
}
const ReferenceContext = createContext<ReferenceLabel | undefined>(undefined);
const FormRuntimeContext = createContext<FormRuntimeState | null>(null);

/** Presentation-only sentinel for an absent optional value, never sent as data. */
const NULLABLE_UNSET = 'unset';

export interface FieldControlProps {
  name: string;
  field: JsonObject;
  value: unknown;
  title: string;
  label: ReactNode;
  help: ReactNode;
  attributes: AriaAttributes & { 'data-form-field': string };
  onChange: (value: unknown, origin?: GroupSelectionOrigin) => void;
  secretNames: string[];
  secretMode: 'reference' | 'value';
}

export interface SchemaFieldDecoration {
  path: readonly string[];
  schema: JsonObject;
  root: JsonObject;
  value: unknown;
  onChange: (value: unknown) => void;
  title: string;
  literal: ReactElement<{ onChange: (value: unknown) => void }>;
}

interface FieldDecorationSlot<Data extends object> {
  component: ComponentType<SchemaFieldDecoration & Data>;
  props: Data;
}

type FieldAttributes = (path: readonly string[]) => AriaAttributes;

type SimpleFieldProps = Readonly<
  Pick<
    FieldControlProps,
    'title' | 'field' | 'value' | 'label' | 'help' | 'attributes' | 'onChange'
  >
>;

function isEmptyValue(value: unknown): boolean {
  return value === undefined || value === null || (Array.isArray(value) && value.length === 0);
}

function nullableBooleanValue(value: unknown): string {
  if (value === true) return 'true';
  if (value === false) return 'false';
  return NULLABLE_UNSET;
}

function readOnlyFieldValue(value: unknown): string {
  if (Array.isArray(value)) return value.join(', ');
  if (typeof value === 'string' || typeof value === 'number') return String(value);
  return '';
}

function ObjectField<Data extends object>({
  title,
  field,
  root,
  value,
  onChange,
  secretNames,
  attempted,
  secretMode,
  path,
  fieldDecoration,
  fieldAttributes,
}: Readonly<{
  title: string;
  field: JsonObject;
  root: JsonObject;
  value: unknown;
  onChange: (value: unknown) => void;
  secretNames: string[];
  attempted: boolean;
  secretMode: 'reference' | 'value';
  path: readonly string[];
  fieldDecoration?: FieldDecorationSlot<Data> | undefined;
  fieldAttributes?: FieldAttributes | undefined;
}>) {
  const fields = schemaObject(field.properties) ?? {};
  const object = useMemo(() => (isObject(value) ? value : {}), [value]);
  const needed = requiredFieldNames(field, object);
  return (
    <fieldset className="min-w-0 space-y-3 border-l border-border pl-3 sm:col-span-2">
      <legend className="max-w-full text-xs font-medium text-foreground [overflow-wrap:anywhere]">
        {title}
      </legend>
      <FormValuesContext.Provider value={object}>
        {orderedProperties({ ...field, properties: fields }).map(([key, child]) => {
          const childSchema = schemaObject(child);
          return childSchema ? (
            <Field
              key={key}
              name={key}
              path={[...path, key]}
              fieldDecoration={fieldDecoration}
              fieldAttributes={fieldAttributes}
              schema={childSchema}
              root={root}
              value={fieldValue(object, key)}
              required={needed.has(key)}
              attempted={attempted}
              secretNames={secretNames}
              secretMode={secretMode}
              onChange={(next) => {
                onChange({ ...object, [key]: next });
              }}
            />
          ) : null;
        })}
      </FormValuesContext.Provider>
    </fieldset>
  );
}

function isWideField(name: string, field: JsonObject): boolean {
  if (field.type === 'object' || field.type === 'boolean') return true;
  if (field['x-urm-multiline'] === true) return true;
  if (
    name === 'person_id' ||
    name === 'account_id' ||
    name === 'group_id' ||
    name === 'grant_id' ||
    name === 'expires_at' ||
    name.endsWith('_at') ||
    field.format === 'date-time'
  ) {
    return true;
  }
  if (field.type === 'array') {
    const items = schemaObject(field.items);
    return Array.isArray(items?.enum);
  }
  return (
    name === 'ca_certificate_pem' ||
    name === 'user_filter' ||
    name === 'body' ||
    name === 'description'
  );
}

function BooleanField({
  title,
  field,
  label,
  help,
  attributes,
  value,
  onChange,
}: Readonly<{
  title: string;
  field: JsonObject;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  value: unknown;
  onChange: (value: unknown) => void;
}>) {
  const t = useText();
  if (isNullableField(field)) {
    // A nullable boolean has three real values; "not set" must stay distinct
    // from `false` so an untouched field never writes a policy the operator
    // did not choose. The wire value is still a JSON boolean or absent.
    return (
      <div className="flex min-w-0 flex-col gap-1.5 sm:col-span-2">
        {label}
        <EnumSelect
          attributes={attributes}
          options={[NULLABLE_UNSET, 'true', 'false']}
          labels={[t('schemaNullableUnset'), t('schemaBooleanTrue'), t('schemaBooleanFalse')]}
          value={nullableBooleanValue(value)}
          onChange={(next) => {
            onChange(next === NULLABLE_UNSET ? undefined : next === 'true');
          }}
          label={title}
          placeholder={t('schemaNullableUnset')}
        />
        {help}
      </div>
    );
  }
  return (
    <label className="flex min-h-11 min-w-0 cursor-pointer items-start gap-2.5 py-3 text-sm leading-5 sm:col-span-2">
      <Checkbox
        {...attributes}
        aria-label={title}
        checked={value === true}
        className="mt-0.5"
        onCheckedChange={(next) => {
          onChange(next === true);
        }}
      />
      <span className="grid min-w-0 flex-1 gap-1">
        {label}
        {help}
      </span>
    </label>
  );
}

export function InlineCreateDialog({
  open,
  onOpenChange,
  onSubmit,
  title,
  description,
  children,
  error,
  pending,
  disabled,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSubmit: (event: { preventDefault: () => void }) => Promise<void>;
  title: string;
  description: string;
  children: ReactNode;
  error: string | null;
  pending: boolean;
  disabled: boolean;
}>) {
  const t = useText();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-md">
        <form
          onSubmit={(e) => {
            void onSubmit(e);
          }}
          className="space-y-4"
        >
          <DialogHeader>
            <DialogTitle className="text-foreground">{title}</DialogTitle>
            <DialogDescription className="text-muted-foreground">{description}</DialogDescription>
          </DialogHeader>
          <div className="space-y-3">
            {children}
            {error ? (
              <p role="alert" className="text-xs text-danger">
                {error}
              </p>
            ) : null}
          </div>
          <div className="flex justify-end gap-2 pt-2">
            <Button
              type="button"
              variant="outline"
              disabled={pending}
              onClick={() => {
                onOpenChange(false);
              }}
            >
              {t('cancel')}
            </Button>
            <Button type="submit" disabled={pending || disabled}>
              {pending ? t('saving') : t('create')}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function CreateSecretInlineDialog({
  open,
  onOpenChange,
  onCreated,
}: Readonly<{
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (secretName: string) => void;
}>) {
  const t = useText();
  const queryClient = useContext(QueryClientContext);
  const [name, setName] = useState('');
  const [value, setValue] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleCreate = async (event: { preventDefault: () => void }) => {
    event.preventDefault();
    const trimmed = name.trim();
    if (!trimmed || !value) return;
    setPending(true);
    setError(null);
    try {
      const created = await api.createSecret({ name: trimmed, value });
      toast.success(t('secretSaved'));
      void queryClient?.invalidateQueries({ queryKey: ['secrets'] });
      onCreated(created.name);
      setName('');
      setValue('');
      onOpenChange(false);
    } catch (err: unknown) {
      const status = (err as { status?: number }).status;
      setError(status === 409 ? t('secretNameConflict') : t('secretSaveFailed'));
    } finally {
      setPending(false);
    }
  };

  return (
    <InlineCreateDialog
      open={open}
      onOpenChange={onOpenChange}
      onSubmit={handleCreate}
      title={t('secretNewTitle')}
      description={t('secretNewDescription')}
      error={error}
      pending={pending}
      disabled={!name.trim() || !value}
    >
      <label className="block space-y-1">
        <span className="text-xs font-medium text-foreground">{t('secretNameLabel')} *</span>
        <Input
          value={name}
          onChange={(e) => {
            setName(e.target.value);
          }}
          placeholder="ldap-bind-password"
          maxLength={255}
          autoFocus
          required
        />
      </label>

      <label className="block space-y-1">
        <span className="text-xs font-medium text-foreground">{t('secretValueLabel')} *</span>
        <Input
          type="password"
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
          }}
          placeholder="••••••••"
          autoComplete="new-password"
          required
        />
      </label>
    </InlineCreateDialog>
  );
}

function SecretField({
  title,
  value,
  secretNames,
  label,
  help,
  attributes,
  onChange,
}: Readonly<{
  title: string;
  value: unknown;
  secretNames: string[];
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
}>) {
  const t = useText();
  const [createOpen, setCreateOpen] = useState(false);
  const [localSecrets, setLocalSecrets] = useState<string[]>([]);
  const CREATE_SPECIAL_VALUE = '__create_new_secret__';
  const allSecrets = useMemo(() => {
    const set = new Set([...secretNames, ...localSecrets]);
    if (typeof value === 'string' && value) set.add(value);
    return Array.from(set);
  }, [secretNames, localSecrets, value]);

  return (
    <div className="space-y-1">
      {label}
      <div className="flex items-center gap-1.5">
        <Select
          value={typeof value === 'string' ? value : ''}
          onValueChange={(val) => {
            if (val === CREATE_SPECIAL_VALUE) {
              setCreateOpen(true);
            } else {
              onChange(val);
            }
          }}
        >
          <SelectTrigger {...attributes} aria-label={title} className="flex-1">
            <SelectValue
              placeholder={
                allSecrets.length > 0 ? t('schemaChooseSecret') : t('secretPlaceholderEmpty')
              }
            />
          </SelectTrigger>
          <SelectContent>
            {allSecrets.map((secret) => (
              <SelectItem key={secret} value={secret}>
                {secret}
              </SelectItem>
            ))}
            <SelectItem
              value={CREATE_SPECIAL_VALUE}
              className="cursor-pointer font-medium text-primary"
            >
              <Plus className="mr-1.5 inline size-3.5" />
              {t('secretCreateInlinePrompt')}
            </SelectItem>
          </SelectContent>
        </Select>
        <Button
          type="button"
          variant="outline"
          size="icon"
          className="size-9 shrink-0"
          title={t('secretCreateInlineAction')}
          aria-label={t('secretCreateInlineAction')}
          onClick={() => {
            setCreateOpen(true);
          }}
        >
          <Plus className="size-4" />
        </Button>
      </div>
      {help}
      {createOpen ? (
        <CreateSecretInlineDialog
          open={createOpen}
          onOpenChange={setCreateOpen}
          onCreated={(newSecret) => {
            setLocalSecrets((prev) => (prev.includes(newSecret) ? prev : [...prev, newSecret]));
            onChange(newSecret);
          }}
        />
      ) : null}
    </div>
  );
}

function EnumField({ title, field, value, label, help, attributes, onChange }: SimpleFieldProps) {
  const t = useText();
  const options = Array.isArray(field.enum)
    ? field.enum.filter((item): item is string => typeof item === 'string')
    : [];
  return (
    <div className="space-y-1">
      {label}
      <EnumSelect
        attributes={attributes}
        options={options}
        labels={enumLabels(field)}
        value={value}
        onChange={onChange}
        label={title}
        placeholder={t('schemaChooseValue')}
      />
      {help}
    </div>
  );
}

function FreeListRows({
  values,
  title,
  max,
  onChange,
}: Readonly<{
  values: string[];
  title: string;
  max: number;
  onChange: (value: string[]) => void;
}>) {
  const t = useText();
  const [draft, setDraft] = useState(() => ({
    rows: values.map((value, id) => ({ id, value })),
    nextId: values.length,
  }));
  const { rows, nextId } = draft;
  // Parent resets are controlled values; ordinary edits/removals retain the row's UI identity.
  if (rows.length !== values.length || rows.some((row, index) => row.value !== values[index])) {
    let availableId = nextId;
    const next = values.map((value, index) => ({ id: rows[index]?.id ?? availableId++, value }));
    setDraft({ rows: next, nextId: availableId });
  }
  const change = (next: typeof rows, availableId = nextId) => {
    setDraft({ rows: next, nextId: availableId });
    onChange(next.map((row) => row.value));
  };
  return (
    <div className="flex flex-col gap-2">
      {rows.map((row, index) => (
        <div key={row.id} className="flex min-w-0 items-center gap-1.5">
          <Input
            aria-label={`${title} ${String(index + 1)}`}
            value={row.value}
            onChange={(event) => {
              change(
                rows.map((entry) =>
                  entry.id === row.id ? { ...entry, value: event.target.value } : entry,
                ),
              );
            }}
          />
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-9 shrink-0 text-muted-foreground hover:text-destructive"
            aria-label={t('formListRemove', { index: index + 1 })}
            onClick={() => {
              change(rows.filter((entry) => entry.id !== row.id));
            }}
          >
            <Trash2 className="size-4" />
          </Button>
        </div>
      ))}
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="h-8 self-start px-2.5 text-xs"
        disabled={rows.length >= max}
        onClick={() => {
          change([...rows, { id: nextId, value: '' }], nextId + 1);
        }}
      >
        <Plus className="mr-1 size-3.5" />
        {t('formListAdd')}
      </Button>
    </div>
  );
}

function ArrayField({
  title,
  value,
  label,
  help,
  attributes,
  onChange,
  field,
}: Readonly<{
  title: string;
  value: unknown;
  label: ReactNode;
  help: ReactNode;
  attributes: FieldControlProps['attributes'];
  onChange: (value: unknown) => void;
  field: JsonObject;
}>) {
  const t = useText();
  const items = schemaObject(field.items) ?? {};
  const options = Array.isArray(items.enum)
    ? items.enum.filter((item): item is string => typeof item === 'string')
    : null;
  const labels = enumLabels(items);
  const values = Array.isArray(value)
    ? value.filter((item): item is string => typeof item === 'string')
    : [];
  const max = Math.min(100, typeof field.maxItems === 'number' ? field.maxItems : 100);
  return (
    <fieldset
      {...attributes}
      className={cn(
        'flex min-w-0 flex-col gap-2 rounded-md border border-border/70 bg-muted/10 p-3',
        options ? 'sm:col-span-2' : '',
      )}
    >
      <legend className="px-1">{label}</legend>
      {options ? (
        options.map((option, index) => (
          <label key={option} className="flex items-center gap-2 text-sm">
            <Checkbox
              aria-label={labels?.[index] ?? option}
              checked={values.includes(option)}
              disabled={!values.includes(option) && values.length >= max}
              onCheckedChange={(checked) => {
                onChange(
                  checked === true ? [...values, option] : values.filter((item) => item !== option),
                );
              }}
            />
            {labels?.[index] ?? (option === '' ? t('schemaEmptyString') : option)}
          </label>
        ))
      ) : (
        <FreeListRows values={values} title={title} max={max} onChange={onChange} />
      )}
      {help}
      {field.uniqueItems === true &&
      (new Set(values).size !== values.length ||
        values.length < Number(field.minItems ?? 0) ||
        values.length > max) ? (
        <span role="alert" className="text-xs text-danger">
          {t('formProblemItems')}
        </span>
      ) : null}
    </fieldset>
  );
}

function NumberField({ title, field, value, label, help, attributes, onChange }: SimpleFieldProps) {
  const t = useText();
  const authoring = useContext(AuthoringDraftContext);
  const registerInvalid = authoring?.registerInvalid;
  const errorId = useId();
  // Invalid numeric text stays local; neither a rounded number nor a string is an answer.
  const [invalidDraft, setInvalidDraft] = useState<string | null>(null);
  const displayed = invalidDraft ?? (typeof value === 'number' ? String(value) : '');
  const type = field.type === 'integer' ? 'integer' : 'number';
  const invalid = displayed !== '' && parseFormNumber(displayed, type) === null;
  const message = t(type === 'integer' ? 'schemaIntegerRange' : 'schemaNumberPrecision');
  const error = invalid ? message : '';
  useLayoutEffect(() => {
    if (invalid) return registerInvalid?.();
  }, [invalid, registerInvalid]);
  return (
    <label className="block space-y-1">
      {label}
      <Input
        {...attributes}
        aria-label={title}
        aria-invalid={invalid || attributes['aria-invalid']}
        aria-describedby={`${attributes['aria-describedby'] ?? ''} ${errorId}`.trim()}
        ref={(input) => {
          input?.setCustomValidity(error);
        }}
        type="number"
        step={field.type === 'integer' ? 1 : 'any'}
        min={typeof field.minimum === 'number' ? field.minimum : undefined}
        max={typeof field.maximum === 'number' ? field.maximum : undefined}
        value={displayed}
        onChange={(event) => {
          const raw = event.target.value;
          const number = parseFormNumber(raw, type);
          const invalid = raw !== '' && number === null;
          event.target.setCustomValidity(invalid ? message : '');
          setInvalidDraft(invalid ? raw : null);
          if (!invalid || !authoring) onChange(raw === '' || invalid ? undefined : number);
        }}
      />
      {help}
      <span id={errorId}>
        {invalid ? (
          <span role="alert" className="block text-xs text-danger">
            {error}
          </span>
        ) : null}
      </span>
    </label>
  );
}

function textInputType(format: unknown, secret: boolean): 'password' | 'email' | 'date' | 'text' {
  if (secret) return 'password';
  if (format === 'email' || format === 'date') return format;
  return 'text';
}

function TextField({
  title,
  field,
  value,
  label,
  help,
  attributes,
  onChange,
  secret = false,
}: SimpleFieldProps & { readonly secret?: boolean }) {
  const multiline = field['x-urm-multiline'] === true;
  return (
    <label className="block space-y-1">
      {label}
      {multiline ? (
        <Textarea
          {...attributes}
          aria-label={title}
          rows={6}
          maxLength={typeof field.maxLength === 'number' ? field.maxLength : undefined}
          minLength={typeof field.minLength === 'number' ? field.minLength : undefined}
          value={typeof value === 'string' ? value : ''}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        />
      ) : (
        <Input
          {...attributes}
          aria-label={title}
          type={textInputType(field.format, secret)}
          maxLength={typeof field.maxLength === 'number' ? field.maxLength : undefined}
          minLength={typeof field.minLength === 'number' ? field.minLength : undefined}
          autoComplete={secret ? 'new-password' : undefined}
          value={typeof value === 'string' ? value : ''}
          onChange={(event) => {
            onChange(event.target.value);
          }}
        />
      )}
      {help}
    </label>
  );
}

type RuntimeFieldProps = Readonly<
  FieldControlProps & { required: boolean; isFormRuntime?: boolean; root: JsonObject }
>;

function isGrantField(name: string, field: JsonObject): boolean {
  return name === 'grant_id' || field.format === 'urm-grant-id';
}

function isDateTimeField(name: string, field: JsonObject): boolean {
  if (field.format === 'date-time') return true;
  return name === 'expires_at' || (name.endsWith('_at') && field.type === 'string');
}

function isSourceField(name: string, field: JsonObject): boolean {
  const declaredKind = typeof field['x-urm-source-kind'] === 'string' && field.type === 'string';
  if (declaredKind) return true;
  return (name.endsWith('_source') || name === 'source') && field.type === 'string' && !field.enum;
}

function declaredSourceKind(field: JsonObject): string | undefined {
  return typeof field['x-urm-source-kind'] === 'string' ? field['x-urm-source-kind'] : undefined;
}

function formRole(formValues: JsonObject): string | undefined {
  return typeof formValues.role === 'string' ? formValues.role : undefined;
}

function formPersonId(formValues: JsonObject): string | undefined {
  return typeof formValues.person_id === 'string' ? formValues.person_id : undefined;
}

/** A top-level typed single person_id field owns the person choice for account pickers. */
function hasTypedSinglePersonId(root: JsonObject): boolean {
  const personField = schemaObject(schemaObject(root.properties)?.person_id);
  if (!personField) return false;
  const normalized = normalizedSchema(personField, root);
  const registry = normalized ? registryField(normalized) : null;
  return registry?.kind === 'person' && registry.shape === 'scalar';
}

/** Managed group binding: the source chosen in the form, when the field names one. */
function managedGroupSourceId(field: JsonObject, formValues: JsonObject): string | undefined {
  const binding = field['x-urm-managed-group-source'];
  if (typeof binding !== 'string') return undefined;
  const source = formValues[binding];
  return typeof source === 'string' ? source : '';
}

function managedRoleGroups(field: JsonObject): JsonObject | undefined {
  const groups = field['x-urm-role-groups'];
  return isObject(groups) ? groups : undefined;
}

function runtimeField(
  props: RuntimeFieldProps,
  formValues: JsonObject,
  runtime: FormRuntimeState | null,
): ReactNode {
  const { field, name, required, root } = props;
  const multiple = field.type === 'array';
  const registry = registryField(field)?.kind;
  if (registry === 'person') {
    return <PersonPickerField {...props} required={required} multiple={multiple} />;
  }
  if (registry === 'account') {
    const linkedPerson = !multiple && hasTypedSinglePersonId(root);
    return (
      <AccountPickerField
        {...props}
        multiple={multiple}
        required={required}
        linkedPerson={linkedPerson}
        linkedPersonId={linkedPerson ? formPersonId(formValues) : undefined}
      />
    );
  }
  if (registry === 'group') {
    const managedSourceId = managedGroupSourceId(field, formValues);
    const roleGroups = managedRoleGroups(field);
    return (
      <GroupPickerField
        {...props}
        key={managedSourceId}
        managedSourceId={managedSourceId}
        origin={runtime?.[name]}
        reportOrigin={runtime !== null}
        role={formRole(formValues)}
        roleGroups={roleGroups}
        single={!multiple}
        required={required}
      />
    );
  }
  if (isGrantField(name, field)) {
    return <GrantPickerField {...props} personId={formPersonId(formValues)} required={required} />;
  }
  if (isDateTimeField(name, field)) {
    return <DateTimePickerField {...props} required={required} />;
  }
  if (isSourceField(name, field)) {
    const managed = Object.values(schemaObject(root.properties) ?? {}).some(
      (child) => schemaObject(child)?.['x-urm-managed-group-source'] === name,
    );
    return (
      <SourcePickerField
        {...props}
        required={required}
        sourceKind={declaredSourceKind(field)}
        managed={managed}
      />
    );
  }
  return null;
}

function isSecretReferenceField(field: JsonObject): boolean {
  return field.type === 'string' && field.format === 'urm-secret-ref';
}

function isWriteOnlyField(field: JsonObject): boolean {
  return field.type === 'string' && (field.writeOnly === true || field.format === 'password');
}

function isPlainInput(field: JsonObject): boolean {
  return field.type === 'string' && Array.isArray(field.enum);
}

function isNumericField(field: JsonObject): boolean {
  return field.type === 'number' || field.type === 'integer';
}

/** Read-only projections keep the label, the value formatting and the disallowed editing. */
type ReadOnlyIdentity = 'person' | 'account' | 'source';

function readOnlyIdentity(field: JsonObject): ReadOnlyIdentity | null {
  if (field.type !== 'string') return null;
  if (field.format === 'urm-person-id') return 'person';
  if (field.format === 'urm-account-id') return 'account';
  if (typeof field['x-urm-source-kind'] === 'string') return 'source';
  return null;
}

function readOnlyDisplayed(field: JsonObject, value: unknown): string {
  const enumIndex = Array.isArray(field.enum) ? field.enum.indexOf(value) : -1;
  return enumLabels(field)?.[enumIndex] ?? readOnlyFieldValue(value);
}

function ReadOnlyTextInput({
  title,
  label,
  help,
  attributes,
  displayed,
}: SimpleFieldProps & Readonly<{ displayed: string }>) {
  return (
    <label className="flex min-w-0 flex-col gap-1.5">
      {label}
      <Input {...attributes} aria-label={title} value={displayed} readOnly />
      {help}
    </label>
  );
}

/** The person a readonly projection resolves through: itself or the form's account owner. */
function readOnlyPersonId(
  identity: ReadOnlyIdentity,
  value: unknown,
  formValues: JsonObject,
): string | undefined {
  if (identity === 'account') return formPersonId(formValues);
  if (identity !== 'person') return undefined;
  return typeof value === 'string' && value ? value : undefined;
}

/** A readonly projection keeps the label of its own registry or source. */
function readOnlyLabel(
  identity: ReadOnlyIdentity,
  labels: {
    person: string | undefined;
    account: string | undefined;
    source: string | undefined;
  },
): string | undefined {
  if (identity === 'person') return labels.person;
  if (identity === 'account') return labels.account;
  return labels.source;
}

/** Keep registry IDs in form data, not in the displayed label. */
function ResolvedReadOnlyField({
  identity,
  ...props
}: SimpleFieldProps & Readonly<{ identity: ReadOnlyIdentity }>) {
  const { value } = props;
  const formValues = useContext(FormValuesContext);
  const session = useContext(SessionContext);
  const canReadPeople = session?.can('people.read') ?? false;
  const raw = readOnlyFieldValue(value);
  const personId = readOnlyPersonId(identity, value, formValues);
  const personQuery = useQuery({
    queryKey: ['person', personId],
    queryFn: () => api.getPerson(personId ?? ''),
    enabled: Boolean(personId) && canReadPeople,
    staleTime: Infinity,
    retry: false,
  });
  const sourcesQuery = useQuery({
    queryKey: ['sources'],
    queryFn: api.listSources,
    enabled: identity === 'source' && Boolean(raw),
  });
  const account =
    identity === 'account' ? personQuery.data?.accounts.find((item) => item.id === raw) : undefined;
  const resolved = readOnlyLabel(identity, {
    person: personQuery.data?.display_name,
    account: account ? accountLoginLabel(account) : undefined,
    source: sourcesQuery.data?.find((item) => item.id === raw)?.name,
  });
  return <ReadOnlyTextInput {...props} displayed={humanText(resolved) ?? humanText(raw) ?? '—'} />;
}

function ReadOnlyField(props: SimpleFieldProps) {
  const { field, title, value, label, help, attributes } = props;
  const reference = useContext(ReferenceContext);
  const format = field.type === 'array' ? schemaObject(field.items)?.format : field.format;
  if (
    reference &&
    format === `urm-${reference.kind}-id` &&
    readOnlyFieldValue(value) === reference.id
  ) {
    return <ReadOnlyTextInput {...props} displayed={humanText(reference.label) ?? '—'} />;
  }
  if (field.type === 'boolean') {
    return (
      <label className="flex min-w-0 items-start gap-2.5 sm:col-span-2">
        <Checkbox {...attributes} aria-label={title} checked={value === true} disabled />
        <span className="min-w-0 flex-1">
          {label}
          {help}
        </span>
      </label>
    );
  }
  const identity = readOnlyIdentity(field);
  if (identity && typeof value === 'string' && value)
    return <ResolvedReadOnlyField {...props} identity={identity} />;
  return <ReadOnlyTextInput {...props} displayed={readOnlyDisplayed(field, value)} />;
}

function plainField(props: RuntimeFieldProps): ReactNode {
  const { field } = props;
  if (isPlainInput(field)) return <EnumField {...props} />;
  if (field.type === 'array') return <ArrayField {...props} />;
  if (isNumericField(field)) return <NumberField {...props} />;
  return <TextField {...props} />;
}

function ScalarField(props: RuntimeFieldProps) {
  const { field, isFormRuntime = true } = props;
  const formValues = useContext(FormValuesContext);
  const runtime = useContext(FormRuntimeContext);

  if (isSecretReferenceField(field)) return <SecretField {...props} />;
  if (isWriteOnlyField(field))
    return props.secretMode === 'value' ? (
      <TextField {...props} secret />
    ) : (
      <SecretField {...props} />
    );
  if (isFormRuntime && field.readOnly === true) return <ReadOnlyField {...props} />;
  if (field.type === 'boolean') return <BooleanField {...props} />;
  if (isFormRuntime) {
    const picker = runtimeField(props, formValues, runtime);
    if (picker) return picker;
  }
  return plainField(props);
}

function fieldTitle(field: JsonObject, name: string): string {
  return typeof field.title === 'string' ? field.title : name;
}

function fieldDescription(field: JsonObject): string | null {
  return typeof field.description === 'string' ? field.description : null;
}

function fieldMissing(field: JsonObject, value: unknown): boolean {
  if (field.type === 'array' && field.uniqueItems === true) {
    return value === undefined || value === null;
  }
  return isEmptyValue(value);
}

function FieldLabel({ title, required }: Readonly<{ title: string; required: boolean }>) {
  return (
    <span className="text-sm font-medium leading-5 text-foreground [overflow-wrap:anywhere]">
      {title}
      {required ? ' *' : ''}
    </span>
  );
}

function FieldHelp({
  id,
  description,
  required,
  invalid,
  requiredMessage,
}: Readonly<{
  id: string;
  description: string | null;
  required: boolean;
  invalid: boolean;
  requiredMessage: string;
}>) {
  return (
    <span id={id}>
      {description ? (
        <span className="block text-xs leading-snug text-muted-foreground [overflow-wrap:anywhere]">
          {description}
        </span>
      ) : null}
      {required && invalid ? (
        <span role="alert" className="block text-xs text-danger">
          {requiredMessage}
        </span>
      ) : null}
    </span>
  );
}

/** Props every schema field shares; decoration plugins extend them. */
interface FieldContract<Data extends object> {
  name: string;
  schema: JsonObject;
  root: JsonObject;
  value: unknown;
  onChange: (value: unknown, origin?: GroupSelectionOrigin) => void;
  secretNames: string[];
  secretMode: 'reference' | 'value';
  attempted: boolean;
  required: boolean;
  path: readonly string[];
  fieldDecoration?: FieldDecorationSlot<Data> | undefined;
}

/** One field renders either a reference control, a nested object, or a scalar with its decoration. */
function ScalarSlot<Data extends object>({
  name,
  schema,
  root,
  value,
  onChange,
  secretNames,
  secretMode,
  attempted,
  required,
  missing,
  path,
  fieldDecoration,
  fieldAttributes,
  field,
  title,
  label,
  help,
  helpId,
}: Readonly<
  FieldContract<Data> & {
    missing: boolean;
    fieldAttributes?: FieldAttributes | undefined;
    field: JsonObject;
    title: string;
    label: ReactNode;
    help: ReactNode;
    helpId: string | undefined;
  }
>): ReactNode {
  const externalAttributes = fieldAttributes?.(path);
  const describedBy = [helpId, externalAttributes?.['aria-describedby']].filter(Boolean).join(' ');
  const wide = !fieldDecoration && isWideField(name, field);
  const scalar = (
    <ScalarField
      name={name}
      field={field}
      root={root}
      value={value}
      title={title}
      label={label}
      help={help}
      required={required}
      isFormRuntime={!fieldDecoration}
      attributes={{
        'aria-required': required,
        'aria-invalid': attempted && required && missing,
        ...externalAttributes,
        'aria-describedby': describedBy || undefined,
        'data-form-field': name,
      }}
      onChange={onChange}
      secretNames={secretNames}
      secretMode={secretMode}
    />
  );
  const literal =
    wide && field.type !== 'boolean' && field.type !== 'array' ? (
      <div className="min-w-0 sm:col-span-2">{scalar}</div>
    ) : (
      scalar
    );
  if (!fieldDecoration) return literal;
  return createElement(fieldDecoration.component, {
    ...fieldDecoration.props,
    path,
    schema,
    root,
    value,
    onChange,
    title,
    literal,
  });
}

function Field<Data extends object>({
  name,
  schema,
  root,
  value,
  onChange,
  secretNames,
  secretMode,
  attempted,
  required,
  path,
  fieldDecoration,
  fieldAttributes,
}: Readonly<FieldContract<Data> & { fieldAttributes?: FieldAttributes | undefined }>) {
  const field = normalizedSchema(schema, root);
  const t = useText();
  const helpId = useId();
  if (!field) return <p role="alert">{t('schemaFieldUnsupported', { name })}</p>;
  const isFormRuntime = !fieldDecoration;
  const rawTitle = fieldTitle(field, name);
  const title = isFormRuntime ? humanizeFieldTitle(rawTitle, name) : rawTitle;
  const description = fieldDescription(field);
  const missing = fieldMissing(field, value);
  const hasHelp = Boolean(description) || (required && attempted && missing);
  const label = <FieldLabel title={title} required={required} />;
  const help = (
    <FieldHelp
      id={helpId}
      description={description}
      required={required}
      invalid={attempted && missing}
      requiredMessage={t('schemaRequired')}
    />
  );
  const reference = resourceReferenceField(field);
  if (reference)
    return (
      <ResourceReferenceField
        title={title}
        label={label}
        help={help}
        value={value}
        onChange={onChange}
        multiple={reference === 'list'}
        readOnly={field.readOnly === true}
      />
    );
  if (field.type === 'object') {
    return (
      <ObjectField
        title={title}
        field={field}
        root={root}
        value={value}
        onChange={onChange}
        secretNames={secretNames}
        secretMode={secretMode}
        attempted={attempted}
        path={path}
        fieldDecoration={fieldDecoration}
        fieldAttributes={fieldAttributes}
      />
    );
  }
  return (
    <ScalarSlot
      name={name}
      schema={schema}
      root={root}
      value={value}
      onChange={onChange}
      secretNames={secretNames}
      secretMode={secretMode}
      attempted={attempted}
      required={required}
      missing={missing}
      path={path}
      fieldDecoration={fieldDecoration}
      fieldAttributes={fieldAttributes}
      field={field}
      title={title}
      label={label}
      help={help}
      helpId={hasHelp ? helpId : undefined}
    />
  );
}

export function SchemaForm<Data extends object = object>({
  schema,
  value,
  onChange,
  secretNames,
  attempted,
  secretMode = 'reference',
  fieldDecoration,
  fieldAttributes,
  registerInvalidDraft,
  lockedValues,
  runtimeState,
  referenceLabel,
}: Readonly<{
  referenceLabel?: ReferenceLabel | undefined;
  schema: unknown;
  value: JsonObject;
  onChange: (value: JsonObject, runtimeState?: FormRuntimeState) => void;
  secretNames: string[];
  attempted: boolean;
  secretMode?: 'reference' | 'value';
  fieldDecoration?: FieldDecorationSlot<Data>;
  fieldAttributes?: FieldAttributes;
  registerInvalidDraft?: (() => () => void) | undefined;
  lockedValues?: JsonObject | undefined;
  runtimeState?: FormRuntimeState | undefined;
}>) {
  const root = schemaObject(schema);
  const t = useText();
  const [overrides, setOverrides] = useState<Set<string>>(() => new Set());
  const computedValues = useMemo(() => {
    const input = lockedValues ? { ...value, ...lockedValues } : value;
    const computedOverrides = lockedValues
      ? new Set([...overrides, ...Object.keys(lockedValues)])
      : overrides;
    const computed = fieldDecoration
      ? input
      : applyComputedDefaults(root ?? {}, input, computedOverrides);
    return lockedValues ? { ...computed, ...lockedValues } : computed;
  }, [fieldDecoration, root, value, overrides, lockedValues]);
  const currentValues = useRef(computedValues);
  const currentRuntime = useRef(runtimeState);
  useInsertionEffect(() => {
    currentValues.current = computedValues;
    currentRuntime.current = runtimeState;
  }, [computedValues, runtimeState]);
  useEffect(() => {
    if (fieldDecoration) return;
    const current = currentValues.current;
    const computedOverrides = lockedValues
      ? new Set([...overrides, ...Object.keys(lockedValues)])
      : overrides;
    const recalculated = applyComputedDefaults(root ?? {}, current, computedOverrides);
    const next = lockedValues ? { ...recalculated, ...lockedValues } : recalculated;
    const keys = Object.keys(next);
    const unchanged =
      keys.length === Object.keys(value).length &&
      keys.every((key) => Object.is(next[key], value[key]));
    if (!unchanged) {
      currentValues.current = next;
      if (currentRuntime.current) onChange(next, currentRuntime.current);
      else onChange(next);
    }
  }, [computedValues, value, onChange, fieldDecoration, lockedValues, overrides, root]);
  const state = useMemo(
    () => (root && supportsSchema(root) ? formState(root, computedValues) : null),
    [root, computedValues],
  );
  const shownValues = useMemo(() => {
    const visibleValues = fieldDecoration ? computedValues : (state?.values ?? computedValues);
    return lockedValues ? { ...visibleValues, ...lockedValues } : visibleValues;
  }, [fieldDecoration, computedValues, state, lockedValues]);
  const authoringDraft = useMemo(
    () => (fieldDecoration ? { registerInvalid: registerInvalidDraft } : null),
    [fieldDecoration, registerInvalidDraft],
  );
  if (!root || !state) return <p role="alert">{t('schemaUnsupported')}</p>;
  const fields = schemaObject(root.properties) ?? {};
  const required = requiredFieldNames(root, shownValues);
  const multiColumn = !fieldDecoration && Object.keys(fields).length > 2;
  return (
    <AuthoringDraftContext.Provider value={authoringDraft}>
      <ReferenceContext.Provider value={referenceLabel}>
        <FormValuesContext.Provider value={shownValues}>
          <FormRuntimeContext.Provider value={runtimeState ?? null}>
            <div
              className={cn(
                'min-w-0',
                multiColumn ? 'grid items-start gap-3 sm:grid-cols-2' : 'space-y-3',
              )}
            >
              {orderedProperties({ ...root, properties: fields }).map(([name, child]) => {
                const childSchema = schemaObject(child);
                return childSchema &&
                  !Object.hasOwn(lockedValues ?? {}, name) &&
                  (fieldDecoration || state.visible.has(name)) ? (
                  <Field
                    key={name}
                    name={name}
                    path={[name]}
                    fieldDecoration={fieldDecoration}
                    fieldAttributes={fieldAttributes}
                    schema={childSchema}
                    root={root}
                    value={fieldValue(shownValues, name)}
                    onChange={(next, origin) => {
                      if (!fieldDecoration && typeof childSchema['x-urm-compute'] === 'string') {
                        setOverrides((previous) => {
                          const updated = new Set(previous);
                          if (next === undefined || next === null || next === '')
                            updated.delete(name);
                          else updated.add(name);
                          return updated;
                        });
                      }
                      const previous = currentValues.current;
                      const retained =
                        !fieldDecoration && previous[name] !== next
                          ? Object.fromEntries(
                              Object.entries(previous).filter(
                                ([key]) =>
                                  schemaObject(fields[key])?.['x-urm-managed-group-source'] !==
                                  name,
                              ),
                            )
                          : previous;
                      const updated = { ...retained, [name]: next };
                      const nextValues = fieldDecoration
                        ? updated
                        : formState(root, updated).values;
                      const mergedValues = lockedValues
                        ? { ...nextValues, ...lockedValues }
                        : nextValues;
                      const mergedRuntime =
                        origin && currentRuntime.current
                          ? { ...currentRuntime.current, [name]: origin }
                          : currentRuntime.current;
                      currentValues.current = mergedValues;
                      currentRuntime.current = mergedRuntime;
                      if (mergedRuntime) onChange(mergedValues, mergedRuntime);
                      else onChange(mergedValues);
                    }}
                    secretNames={secretNames}
                    secretMode={secretMode}
                    required={required.has(name)}
                    attempted={attempted}
                  />
                ) : null;
              })}
            </div>
          </FormRuntimeContext.Provider>
        </FormValuesContext.Provider>
      </ReferenceContext.Provider>
    </AuthoringDraftContext.Provider>
  );
}
