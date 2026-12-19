import { buildProxyUrl } from "../api/client";

export interface LocalBookMeta {
  itemId: string;
  title: string;
  format: string;
  fileName: string;
  size: number;
  lastModified: number;
  addedAt: string;
  lastOpenedAt?: string;
}

interface LocalBookRecord extends LocalBookMeta {
  data: ArrayBuffer;
}

export interface LocalBookSource {
  itemId: string;
  title: string;
  format: string;
  url?: string;
  downloadId?: string;
  data?: ArrayBuffer;
  filePath?: string;
}

const DB_NAME = "mythra-local-library";
const STORE_NAME = "books";
const EVENT_NAME = "mythra:local-library-changed";

export const LOCAL_BOOK_ACCEPT = ".epub,.pdf,.cbz,.zip,.mobi";
const SUPPORTED_EXTENSIONS = ["epub", "pdf", "cbz", "zip", "mobi"] as const;

export const SAMPLE_BOOK = {
  itemId: "local:exemplo-standard-ebooks",
  title: "Pride and Prejudice (Standard Ebooks)",
  fileName: "pride-and-prejudice.epub",
  format: "epub",
  url: "https://standardebooks.org/ebooks/jane-austen/pride-and-prejudice/downloads/jane-austen_pride-and-prejudice.epub",
} as const;

function emitLibraryChange(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event(EVENT_NAME));
  }
}

export function onLocalLibraryChange(handler: () => void): () => void {
  if (typeof window === "undefined") {
    return () => undefined;
  }
  window.addEventListener(EVENT_NAME, handler);
  window.addEventListener("focus", handler);
  return () => {
    window.removeEventListener(EVENT_NAME, handler);
    window.removeEventListener("focus", handler);
  };
}

export function extensionFromFileName(fileName: string): string {
  const parts = fileName.trim().toLowerCase().split(".");
  return parts.length > 1 ? (parts[parts.length - 1] ?? "") : "";
}

function hashString(value: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return (hash >>> 0).toString(16).padStart(8, "0");
}

function sanitizeItemPart(value: string): string {
  return value
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[^a-zA-Z0-9._-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "")
    .slice(0, 48);
}

export function makeLocalItemId(fileName: string, size: number, lastModified: number): string {
  const safeName = sanitizeItemPart(fileName.replace(/\.[^.]+$/, "")) || "livro-local";
  const hash = hashString(`${fileName}|${size}|${lastModified}`);
  return `local:${hash}:${safeName}`;
}

export function titleFromFileName(fileName: string): string {
  return fileName.replace(/\.[^.]+$/, "").replace(/[_-]+/g, " ").trim() || "Livro local";
}

function openDatabase(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === "undefined") {
      reject(new Error("IndexedDB não está disponível neste WebView."));
      return;
    }
    const request = indexedDB.open(DB_NAME, 1);
    request.onupgradeneeded = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains(STORE_NAME)) {
        database.createObjectStore(STORE_NAME, { keyPath: "itemId" });
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("Falha ao abrir a biblioteca local."));
  });
}

function transactionDone(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () =>
      reject(transaction.error ?? new Error("Falha na biblioteca local."));
    transaction.onabort = () =>
      reject(transaction.error ?? new Error("Operação da biblioteca local cancelada."));
  });
}

async function withStore<T>(
  mode: IDBTransactionMode,
  operation: (store: IDBObjectStore, transaction: IDBTransaction) => Promise<T> | T,
): Promise<T> {
  const database = await openDatabase();
  const transaction = database.transaction(STORE_NAME, mode);
  const store = transaction.objectStore(STORE_NAME);
  const value = await operation(store, transaction);
  await transactionDone(transaction);
  database.close();
  return value;
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("Falha ao ler a biblioteca local."));
  });
}

function normalizeBuffer(bytes: ArrayBuffer | Uint8Array): ArrayBuffer {
  if (bytes instanceof ArrayBuffer) {
    return bytes.slice(0);
  }
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

async function storeBook(
  meta: LocalBookMeta,
  data: ArrayBuffer,
): Promise<void> {
  try {
    await withStore("readwrite", (store) => {
      const record: LocalBookRecord = { ...meta, data };
      store.put(record);
    });
  } catch {
    // Sem IndexedDB (modo privado/WebView restrita): o arquivo ainda abre na
    // sessão atual; apenas não fica listado na Biblioteca local.
  }
  emitLibraryChange();
}

export async function saveLocalBookBytes(input: {
  itemId: string;
  fileName: string;
  title?: string;
  format?: string;
  bytes: ArrayBuffer | Uint8Array;
  lastModified?: number;
}): Promise<{ meta: LocalBookMeta; source: LocalBookSource }> {
  const format = (input.format || extensionFromFileName(input.fileName)).toLowerCase();
  const data = normalizeBuffer(input.bytes);
  const meta: LocalBookMeta = {
    itemId: input.itemId,
    title: input.title?.trim() || titleFromFileName(input.fileName),
    format,
    fileName: input.fileName,
    size: data.byteLength,
    lastModified: input.lastModified ?? 0,
    addedAt: new Date().toISOString(),
    lastOpenedAt: new Date().toISOString(),
  };
  await storeBook(meta, data);
  return {
    meta,
    source: {
      itemId: meta.itemId,
      title: meta.title,
      format: meta.format,
      data: data.slice(0),
      filePath: `local://${meta.fileName}`,
    },
  };
}

export async function openLocalBookFile(
  file: File,
): Promise<{ meta: LocalBookMeta; source: LocalBookSource }> {
  const format = extensionFromFileName(file.name);
  if (!(SUPPORTED_EXTENSIONS as readonly string[]).includes(format)) {
    throw new Error(
      `Formato .${format || "?"} não suportado aqui. Escolha um arquivo .epub, .pdf, .cbz, .zip ou .mobi.`,
    );
  }
  const data = await file.arrayBuffer();
  const itemId = makeLocalItemId(file.name, file.size, file.lastModified);
  return saveLocalBookBytes({
    itemId,
    fileName: file.name,
    format,
    bytes: data,
    lastModified: file.lastModified,
  });
}

export async function saveCurrentBookAsLocal(input: {
  itemId: string;
  title: string;
  format: string;
  fileName?: string;
  bytes: ArrayBuffer | Uint8Array;
}): Promise<{ meta: LocalBookMeta; source: LocalBookSource }> {
  const fileName =
    input.fileName ??
    `${sanitizeItemPart(input.title) || "livro"}.${input.format.toLowerCase() || "epub"}`;
  return saveLocalBookBytes({
    itemId: input.itemId,
    fileName,
    title: input.title,
    format: input.format,
    bytes: input.bytes,
  });
}

export async function listLocalBooks(): Promise<LocalBookMeta[]> {
  try {
    const records = await withStore("readonly", (store) =>
      requestResult(store.getAll() as IDBRequest<LocalBookRecord[]>),
    );
    return records
      .map((record) => {
        const { data: _data, ...meta } = record;
        return meta;
      })
      .sort((left, right) => {
        const leftTime = Date.parse(left.lastOpenedAt ?? left.addedAt);
        const rightTime = Date.parse(right.lastOpenedAt ?? right.addedAt);
        return rightTime - leftTime;
      });
  } catch {
    return [];
  }
}

export async function loadLocalBookData(itemId: string): Promise<ArrayBuffer | null> {
  try {
    const record = await withStore("readonly", (store) =>
      requestResult(store.get(itemId) as IDBRequest<LocalBookRecord | undefined>),
    );
    if (!record?.data) {
      return null;
    }
    return record.data.slice(0);
  } catch {
    return null;
  }
}

export async function removeLocalBook(itemId: string): Promise<void> {
  try {
    await withStore("readwrite", (store) => {
      store.delete(itemId);
    });
  } catch {
    // ignore
  }
  emitLibraryChange();
}

export async function touchLocalBook(itemId: string): Promise<void> {
  try {
    await withStore("readwrite", async (store) => {
      const record = await requestResult(
        store.get(itemId) as IDBRequest<LocalBookRecord | undefined>,
      );
      if (record) {
        store.put({ ...record, lastOpenedAt: new Date().toISOString() });
      }
    });
    emitLibraryChange();
  } catch {
    // ignore
  }
}

function isZipSignature(bytes: ArrayBuffer): boolean {
  const signature = new Uint8Array(bytes.slice(0, 4));
  return (
    signature.length >= 4 &&
    signature[0] === 0x50 &&
    signature[1] === 0x4b &&
    signature[2] === 0x03 &&
    signature[3] === 0x04
  );
}

function extractMetaRefreshUrl(html: string): string | null {
  const metaTag = html.match(/<meta[^>]+http-equiv=["']?refresh["']?[^>]*>/i)?.[0] ?? "";
  if (!metaTag) {
    return null;
  }
  const content = metaTag.match(/content=["']([^"']+)["']/i)?.[1] ?? "";
  const urlMatch = content.match(/url\s*=\s*([^'">\s]+)/i);
  return urlMatch?.[1]?.trim() || null;
}

async function fetchSampleBytes(url: string): Promise<ArrayBuffer> {
  const proxyUrl = await buildProxyUrl({
    url,
    headers: { Accept: "application/epub+zip,text/html;q=0.9,*/*;q=0.8" },
  });
  const response = await fetch(proxyUrl);
  if (!response.ok) {
    throw new Error(
      `Não foi possível baixar o EPUB de exemplo do Standard Ebooks (HTTP ${response.status}). Verifique a conexão e tente novamente.`,
    );
  }
  const bytes = await response.arrayBuffer();
  if (isZipSignature(bytes)) {
    return bytes;
  }
  // O Standard Ebooks entrega primeiro uma página "Your Download Has Started!"
  // com meta refresh para a URL definitiva (com download-token).
  const html = new TextDecoder("utf-8", { fatal: false }).decode(
    bytes.slice(0, 64 * 1024),
  );
  const refreshUrl = extractMetaRefreshUrl(html);
  if (!refreshUrl) {
    throw new Error(
      "O servidor de exemplo não retornou um arquivo EPUB válido (assinatura ZIP ausente).",
    );
  }
  const absoluteUrl = new URL(refreshUrl, url).toString();
  const secondProxyUrl = await buildProxyUrl({
    url: absoluteUrl,
    headers: {
      Accept: "application/epub+zip,*/*;q=0.8",
      Referer: "https://standardebooks.org/",
    },
  });
  const secondResponse = await fetch(secondProxyUrl);
  if (!secondResponse.ok) {
    throw new Error(
      `Não foi possível baixar o EPUB de exemplo após o redirecionamento (HTTP ${secondResponse.status}).`,
    );
  }
  const secondBytes = await secondResponse.arrayBuffer();
  if (!isZipSignature(secondBytes)) {
    throw new Error(
      "O redirecionamento do Standard Ebooks não retornou um arquivo EPUB válido.",
    );
  }
  return secondBytes;
}

export async function fetchSampleLocalBook(): Promise<{
  meta: LocalBookMeta;
  source: LocalBookSource;
}> {
  const bytes = await fetchSampleBytes(SAMPLE_BOOK.url);
  return saveLocalBookBytes({
    itemId: SAMPLE_BOOK.itemId,
    fileName: SAMPLE_BOOK.fileName,
    title: SAMPLE_BOOK.title,
    format: SAMPLE_BOOK.format,
    bytes,
  });
}
