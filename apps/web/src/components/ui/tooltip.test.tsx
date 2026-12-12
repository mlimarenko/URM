import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { expect, it } from 'vitest';
import { I18nProvider } from '@/i18n/I18nProvider';
import { Tooltip, TooltipContent, TooltipTrigger } from './tooltip';

it('shows the tooltip content when its trigger receives focus', async () => {
  localStorage.setItem('urm.language', 'ru');
  render(
    <I18nProvider>
      <Tooltip>
        <TooltipTrigger>hover target</TooltipTrigger>
        <TooltipContent>Remove block</TooltipContent>
      </Tooltip>
    </I18nProvider>,
  );
  await userEvent.tab();
  expect(await screen.findByRole('tooltip')).toHaveTextContent('Remove block');
});
