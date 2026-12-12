/** Release identity baked at build time: the image passes `URM_GIT_REVISION`. */
export const RELEASE = import.meta.env.VITE_URM_RELEASE ?? 'dev';
