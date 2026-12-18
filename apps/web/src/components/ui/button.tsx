import * as React from 'react';
import { Slot } from '@radix-ui/react-slot';
import { cva, type VariantProps } from 'class-variance-authority';

import { cn } from '@/lib/utils';

const buttonVariants = cva(
  'inline-flex shrink-0 items-center justify-center gap-2 whitespace-nowrap rounded-md text-sm font-medium transition-colors disabled:pointer-events-none disabled:opacity-50 disabled:cursor-not-allowed [&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0',
  {
    variants: {
      variant: {
        // Solid palette pairs meet contrast at full opacity; fading their
        // background can invalidate an otherwise accepted brand color.
        default: 'bg-primary text-primary-foreground shadow-xs hover:shadow-sm',
        destructive: 'bg-destructive text-destructive-foreground shadow-xs hover:shadow-sm',
        outline:
          'border border-input bg-background shadow-xs hover:bg-accent hover:text-accent-foreground',
        secondary: 'bg-secondary text-secondary-foreground shadow-xs hover:bg-secondary/80',
        ghost: 'hover:bg-accent hover:text-accent-foreground',
        link: 'text-primary underline-offset-4 hover:underline',
      },
      size: {
        default: 'h-9 px-4 py-2 max-sm:min-h-11',
        xs: 'h-6 gap-1 rounded-md px-2 text-xs max-sm:min-h-11',
        sm: 'h-8 rounded-md px-3 text-xs max-sm:min-h-11',
        lg: 'h-10 rounded-md px-8 max-sm:min-h-11',
        icon: 'size-9 max-sm:size-11',
        'icon-xs': 'size-6 rounded-md max-sm:size-11',
        'icon-sm': 'size-8 max-sm:size-11',
        'icon-lg': 'size-10 max-sm:size-11',
      },
    },
    compoundVariants: [
      {
        size: ['default', 'xs', 'sm', 'lg'],
        className: 'max-sm:h-auto max-sm:max-w-full max-sm:wrap-anywhere max-sm:whitespace-normal',
      },
    ],
    defaultVariants: {
      variant: 'default',
      size: 'default',
    },
  },
);

interface ButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>, VariantProps<typeof buttonVariants> {
  asChild?: boolean;
}

const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant, size, asChild = false, ...props }, ref) => {
    const Comp = asChild ? Slot : 'button';
    return (
      <Comp className={cn(buttonVariants({ variant, size, className }))} ref={ref} {...props} />
    );
  },
);
Button.displayName = 'Button';

export { Button };
