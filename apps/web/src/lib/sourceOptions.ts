const SOURCE_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * Параметр `source` в адресе — идентификатор источника. Значение другого вида
 * (например, вставленное руками имя) фильтром не считается: API ждёт UUID и
 * отвечает 400, а страница показывала бы сырой отказ.
 */
export function isSourceId(value: unknown): value is string {
  return typeof value === 'string' && SOURCE_ID.test(value);
}
