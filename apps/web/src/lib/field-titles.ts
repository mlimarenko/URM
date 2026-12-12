export function humanizeFieldTitle(rawTitle: string, name: string): string {
  const title = rawTitle
    .replace(/\s*\(ID\s+реестра\)/gi, '')
    .replace(/\s*\(дата\s+и\s+время\s+RFC3339\)/gi, '')
    .trim();

  if (title === 'Человек' || name === 'person_id') {
    return 'Сотрудник';
  }
  if (title === 'Доступ до' || name === 'expires_at') {
    return 'Срок доступа';
  }
  if (name === 'account_id' && (!title || title === 'account_id')) {
    return 'Учётная запись';
  }
  if (name === 'group_id' && (!title || title === 'group_id')) {
    return 'Группа доступа';
  }
  return title || name;
}
