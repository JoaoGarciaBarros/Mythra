/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** URL base do mythra-core (padrão: http://127.0.0.1:8787). */
  readonly VITE_API_URL?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
