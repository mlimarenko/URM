import * as React from 'react';
import { Minus, Plus } from 'lucide-react';

import { cn } from '@/lib/utils';
import { Button } from './button';

const Input = React.forwardRef<HTMLInputElement, React.ComponentProps<'input'>>(
  ({ className, type, ...props }, ref) => {
    return (
      <input
        type={type}
        className={cn(
          'flex h-9 w-full min-w-0 rounded-md border border-input bg-transparent px-3 py-1 text-base shadow-xs transition-colors file:border-0 file:bg-transparent file:text-sm file:font-medium file:text-foreground placeholder:text-muted-foreground disabled:cursor-not-allowed disabled:bg-muted disabled:text-muted-foreground disabled:shadow-none aria-invalid:border-danger md:text-sm max-sm:min-h-11',
          className,
        )}
        ref={ref}
        {...props}
      />
    );
  },
);
Input.displayName = 'Input';

interface IntegerInputProps {
  id: string;
  value: string;
  min: number;
  max: number;
  decreaseLabel: string;
  increaseLabel: string;
  descriptionId?: string;
  disabled?: boolean;
  onValueChange: (value: string) => void;
}

function IntegerInput({
  id,
  value,
  min,
  max,
  decreaseLabel,
  increaseLabel,
  descriptionId,
  disabled = false,
  onValueChange,
}: Readonly<IntegerInputProps>) {
  const input = React.useRef<HTMLInputElement>(null);

  function step(direction: -1 | 1) {
    const field = input.current;
    if (!field) return;
    const previous = field.value;
    if (direction > 0) field.stepUp();
    else field.stepDown();
    const next = field.value;
    // Keep DOM changes on the controlled input in the React update.
    field.value = previous;
    onValueChange(next);
  }

  return (
    <div className="flex min-w-0 items-center gap-1">
      <Input
        ref={input}
        id={id}
        type="number"
        inputMode="numeric"
        min={min}
        max={max}
        step={1}
        aria-describedby={descriptionId}
        disabled={disabled}
        value={value}
        onChange={(event) => {
          onValueChange(event.target.value);
        }}
        className="max-md:h-11"
      />
      <Button
        type="button"
        variant="outline"
        size="icon"
        className="max-md:size-11"
        aria-label={decreaseLabel}
        aria-controls={id}
        disabled={disabled || value === '' || Number(value) <= min}
        onClick={() => {
          step(-1);
        }}
      >
        <Minus aria-hidden="true" />
      </Button>
      <Button
        type="button"
        variant="outline"
        size="icon"
        className="max-md:size-11"
        aria-label={increaseLabel}
        aria-controls={id}
        disabled={disabled || Number(value) >= max}
        onClick={() => {
          step(1);
        }}
      >
        <Plus aria-hidden="true" />
      </Button>
    </div>
  );
}

export { Input, IntegerInput };
