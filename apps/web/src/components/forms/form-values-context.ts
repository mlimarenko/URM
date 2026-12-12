import { createContext } from 'react';
import type { JsonObject } from './schema-model';

export const FormValuesContext = createContext<JsonObject>({});
