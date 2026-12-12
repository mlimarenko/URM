import { expect, it } from 'vitest';
import { screen } from '@testing-library/react';
import { renderWithProviders } from '@/test/render';
import { ResourcePlanLimitations } from './resource-plan-limitations';

it('renders provider-declared plan warnings without raw marker text', () => {
  renderWithProviders(
    <ResourcePlanLimitations
      limitations={['external_writer_race', 'destination_parent_metadata']}
    />,
  );
  expect(
    screen.getByText('Внешний участник может изменить объект между проверкой и записью.'),
  ).toBeVisible();
  expect(
    screen.getByText(
      'Операция изменяет служебные метки версии, времени или автора у контейнера назначения. Учётной записи подключения нужны права записи в этот контейнер. Публичные атрибуты родителя не меняются.',
    ),
  ).toBeVisible();
  expect(screen.queryByText('destination_parent_metadata')).toBeNull();
});

it('keeps an operation without declared limitations explicit', () => {
  renderWithProviders(<ResourcePlanLimitations limitations={[]} />);
  expect(screen.getByText('Нет указанных ограничений')).toBeVisible();
});
