import type { PendingMessage } from "./api";

export type MainChatFile = {
  key: string;
  name: string;
  file?: File;
  id?: string;
};
export type RefreshDraft = {
  text: string;
  replyId: string | null;
  files: MainChatFile[];
  attempt: PendingMessage | null;
};

type StoredDraft = RefreshDraft & { id: string; expires: number };

const handoff = "tend.main-chat-refresh.v1";
const lifetime = 24 * 60 * 60 * 1000;

export function refreshDraftId() {
  try {
    return sessionStorage.getItem(handoff);
  } catch {
    return null;
  }
}

function database() {
  return new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open(handoff, 1);
    request.onupgradeneeded = () => {
      const store = request.result.createObjectStore("drafts", {
        keyPath: "id",
      });
      store.createIndex("expires", "expires");
    };
    request.onerror = () => reject(request.error);
    let blocked = false;
    request.onblocked = () => {
      blocked = true;
      reject(new Error("Draft storage is blocked"));
    };
    request.onsuccess = () => {
      if (blocked) request.result.close();
      else resolve(request.result);
    };
  });
}

async function transaction<T>(
  mode: IDBTransactionMode,
  work: (store: IDBObjectStore) => IDBRequest<T>,
) {
  const db = await database();
  try {
    return await new Promise<T>((resolve, reject) => {
      const tx = db.transaction("drafts", mode);
      const request = work(tx.objectStore("drafts"));
      tx.onabort = () => reject(tx.error);
      tx.oncomplete = () => resolve(request.result);
    });
  } finally {
    db.close();
  }
}

export async function saveRefreshDraft(
  draft: RefreshDraft,
  signal: AbortSignal,
) {
  const id = crypto.randomUUID();
  const now = Date.now();
  const files = draft.files.map((file) =>
    file.id ? { key: file.key, name: file.name, id: file.id } : file,
  );
  const record: StoredDraft = { ...draft, files, id, expires: now + lifetime };
  await transaction("readwrite", (store) => {
    const old = store.index("expires").openCursor(IDBKeyRange.upperBound(now));
    old.onsuccess = () => {
      old.result?.delete();
      old.result?.continue();
    };
    return store.put(record);
  });
  try {
    signal.throwIfAborted();
    sessionStorage.setItem(handoff, id);
  } catch (error) {
    await discardRefreshDraft(id).catch(() => {});
    throw error;
  }
  return id;
}

export async function loadRefreshDraft(id: string): Promise<RefreshDraft> {
  const draft: StoredDraft | undefined = await transaction(
    "readonly",
    (store) => store.get(id),
  );
  if (!draft) throw new Error("Refresh draft not found");
  return draft;
}

export async function discardRefreshDraft(id: string) {
  if (refreshDraftId() === id) sessionStorage.removeItem(handoff);
  await transaction("readwrite", (store) => store.delete(id));
}
