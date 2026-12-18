import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { useText } from '@/i18n/messages';
import type { AriaAttributes } from 'react';

/** Radix reserves the empty value for its placeholder; schema literals do not. */
export function EnumSelect({
  options,
  value,
  onChange,
  label,
  placeholder,
  disabled = false,
  attributes,
  labels,
}: Readonly<{
  options: readonly string[];
  labels?: readonly string[] | undefined;
  value: unknown;
  onChange: (value: string) => void;
  label: string;
  placeholder: string;
  disabled?: boolean;
  attributes?: AriaAttributes & { 'data-form-field'?: string; id?: string };
}>) {
  const t = useText();
  const selected = typeof value === 'string' ? options.indexOf(value) : -1;
  return (
    <Select
      value={selected < 0 ? '' : String(selected)}
      disabled={disabled}
      onValueChange={(index) => {
        const option = options[Number(index)];
        if (option !== undefined) onChange(option);
      }}
    >
      <SelectTrigger {...attributes} aria-label={label}>
        <SelectValue placeholder={placeholder} />
      </SelectTrigger>
      <SelectContent>
        {options.map((option, index) => (
          <SelectItem key={String(index)} value={String(index)}>
            {labels?.[index] ?? (option === '' ? t('schemaEmptyString') : optionLabel(option))}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

function optionLabel(option: string): string {
  return option.trim() === '' ? JSON.stringify(option) : option;
}
