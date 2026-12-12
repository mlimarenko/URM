// URM-STUB(dev): единственный флаг включения моков.
// Перехват разрешён только явным dev-флагом; production всегда использует API.
export const MOCKS_ENABLED = import.meta.env.DEV && import.meta.env.VITE_URM_MOCKS === 'on';

export type DevRole = 'urm-admin' | 'urm-operator' | 'urm-readonly' | 'none';
export type DevScenario = '' | 'empty' | 'error' | 'slow' | 'denied';

const ROLE_KEY = 'urm.dev.role';
const SCENARIO_KEY = 'urm.dev.scenario';

export const DEV_ROLES: { value: DevRole; label: string; hint: string }[] = [
  { value: 'urm-admin', label: 'Администратор', hint: 'все права' },
  { value: 'urm-operator', label: 'Оператор', hint: 'люди, доступы, запуски' },
  { value: 'urm-readonly', label: 'Только чтение', hint: 'отчёты и журнал' },
  { value: 'none', label: 'Без роли', hint: 'доступ запрещён' },
];

export const DEV_SCENARIOS: { value: DevScenario; label: string }[] = [
  { value: '', label: 'Обычные данные' },
  { value: 'empty', label: 'Пусто' },
  { value: 'error', label: 'Ошибка сервера' },
  { value: 'slow', label: 'Долго грузится' },
  { value: 'denied', label: 'Нет роли в URM' },
];

export function readDevRole(): DevRole {
  if (typeof window === 'undefined') return 'urm-admin';
  const role = window.localStorage.getItem(ROLE_KEY);
  return DEV_ROLES.find((item) => item.value === role)?.value ?? 'urm-admin';
}

export function readDevScenario(): DevScenario {
  if (typeof window === 'undefined') return '';
  const scenario = window.localStorage.getItem(SCENARIO_KEY);
  return DEV_SCENARIOS.find((item) => item.value === scenario)?.value ?? '';
}

export function writeDevRole(role: DevRole) {
  window.localStorage.setItem(ROLE_KEY, role);
}

export function writeDevScenario(scenario: DevScenario) {
  if (scenario) window.localStorage.setItem(SCENARIO_KEY, scenario);
  else window.localStorage.removeItem(SCENARIO_KEY);
}
