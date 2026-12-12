import type { ReactNode } from 'react';
import { ChildCatalogContext, type ChildCatalog } from './child-catalog';

export function ChildCatalogProvider({
  value,
  children,
}: Readonly<{ value: ChildCatalog; children: ReactNode }>) {
  return <ChildCatalogContext.Provider value={value}>{children}</ChildCatalogContext.Provider>;
}
