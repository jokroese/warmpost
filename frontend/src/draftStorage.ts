export type ComposerDraft = {
  text: string;
  name: string;
  image: string | null;
  imageName: string;
  selectedRecipientIds: string[];
  selectedPrinterIds: string[];
  allConnections: boolean;
  previewId: string;
};

export type Submission = Readonly<{
  recipient_ids: readonly string[];
  preview_id: string;
  printer_ids: readonly string[];
  all: boolean;
  idempotency_key: string;
}>;

const drafts = "drafts";
const submissions = "pending-submissions";
const maxImageBytes = 5 * 1024 * 1024;
const maxImageDataLength = 4 * Math.ceil(maxImageBytes / 3) + 256;

let database: Promise<IDBDatabase> | undefined;
const memoryDrafts = new Map<string, ComposerDraft | null>();
const memorySubmissions = new Map<string, Submission>();
const unsavedDrafts = new Set<string>();
const unsavedSubmissions = new Set<string>();

function openDatabase() {
  if (database) return database;

  const opening = new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open("warmpost-composer", 1);
    let abandoned = false;
    const timeout = setTimeout(fail, 2_000);

    function fail() {
      abandoned = true;
      clearTimeout(timeout);
      reject(new Error("Browser draft storage is unavailable."));
    }

    request.onblocked = fail;
    request.onerror = fail;
    request.onupgradeneeded = () => {
      request.result.createObjectStore(drafts);
      request.result.createObjectStore(submissions);
    };
    request.onsuccess = () => {
      clearTimeout(timeout);
      const connection = request.result;
      if (abandoned) {
        connection.close();
        return;
      }
      connection.onversionchange = () => {
        connection.close();
        if (database === opening) database = undefined;
      };
      connection.onclose = () => {
        if (database === opening) database = undefined;
      };
      resolve(connection);
    };
  });
  database = opening;
  void opening.catch(() => {
    if (database === opening) database = undefined;
  });
  return opening;
}

async function transact<T>(
  stores: string[],
  mode: IDBTransactionMode,
  run: (tx: IDBTransaction, result: (value: T) => void) => void,
) {
  const connection = await openDatabase();
  return new Promise<T>((resolve, reject) => {
    const options: IDBTransactionOptions | undefined =
      mode === "readwrite" && stores.includes(submissions)
        ? { durability: "strict" }
        : undefined;
    const tx = connection.transaction(stores, mode, options);
    let result: T;
    tx.oncomplete = () => resolve(result);
    tx.onabort = () => reject(tx.error);
    run(tx, (value) => {
      result = value;
    });
  });
}

function freezeSubmission(submission: Submission): Submission {
  return Object.freeze({
    ...submission,
    recipient_ids: Object.freeze([...submission.recipient_ids]),
    printer_ids: Object.freeze([...submission.printer_ids]),
  });
}

export async function loadDraft(accountId: string) {
  try {
    const saved = await transact<{
      draft: ComposerDraft | null;
      pendingSubmission: Submission | null;
    }>([drafts, submissions], "readonly", (tx, result) => {
      const draft = tx.objectStore(drafts).get(accountId);
      const pending = tx.objectStore(submissions).get(accountId);
      pending.onsuccess = () => {
        result({
          draft: draft.result ?? null,
          pendingSubmission: pending.result
            ? freezeSubmission(pending.result)
            : null,
        });
      };
    });
    if (!unsavedDrafts.has(accountId)) {
      memoryDrafts.set(accountId, saved.draft);
    }
    if (saved.pendingSubmission) {
      memorySubmissions.set(accountId, saved.pendingSubmission);
      unsavedSubmissions.delete(accountId);
    } else if (!unsavedSubmissions.has(accountId)) {
      memorySubmissions.delete(accountId);
    }
    return {
      draft: memoryDrafts.get(accountId) ?? null,
      pendingSubmission: memorySubmissions.get(accountId) ?? null,
      durable:
        !unsavedDrafts.has(accountId) && !unsavedSubmissions.has(accountId),
    };
  } catch {
    return {
      draft: memoryDrafts.get(accountId) ?? null,
      pendingSubmission: memorySubmissions.get(accountId) ?? null,
      durable: false,
    };
  }
}

async function writeDraft(accountId: string, draft: ComposerDraft | null) {
  memoryDrafts.set(accountId, draft);
  unsavedDrafts.add(accountId);
  try {
    await transact([drafts], "readwrite", (tx) => {
      const store = tx.objectStore(drafts);
      if (draft) {
        store.put(draft, accountId);
      } else {
        store.delete(accountId);
      }
    });
    if (memoryDrafts.get(accountId) === draft) unsavedDrafts.delete(accountId);
    return true;
  } catch {
    return false;
  }
}

export function saveDraft(accountId: string, draft: ComposerDraft) {
  const image =
    draft.image && draft.image.length <= maxImageDataLength
      ? draft.image
      : null;
  return writeDraft(accountId, {
    ...draft,
    image,
    imageName: image ? draft.imageName : "",
    previewId: draft.image && !image ? "" : draft.previewId,
    selectedRecipientIds: [...draft.selectedRecipientIds],
    selectedPrinterIds: [...draft.selectedPrinterIds],
  });
}

export function clearDraft(accountId: string) {
  return writeDraft(accountId, null);
}

export async function clearAccountDrafts(accountId: string) {
  memoryDrafts.set(accountId, null);
  unsavedDrafts.add(accountId);
  memorySubmissions.delete(accountId);
  unsavedSubmissions.delete(accountId);
  try {
    await transact([drafts, submissions], "readwrite", (tx) => {
      tx.objectStore(drafts).delete(accountId);
      tx.objectStore(submissions).delete(accountId);
    });
    if (memoryDrafts.get(accountId) === null) unsavedDrafts.delete(accountId);
    return true;
  } catch {
    return false;
  }
}

export async function savePendingSubmission(
  accountId: string,
  submission: Submission,
) {
  const proposed = freezeSubmission(submission);
  try {
    const saved = await transact<Submission>(
      [submissions],
      "readwrite",
      (tx, result) => {
        const store = tx.objectStore(submissions);
        const current = store.get(accountId);
        current.onsuccess = () => {
          if (current.result) {
            result(freezeSubmission(current.result));
            return;
          }
          const pending = unsavedSubmissions.has(accountId)
            ? (memorySubmissions.get(accountId) ?? proposed)
            : proposed;
          store.add(pending, accountId);
          result(pending);
        };
      },
    );
    memorySubmissions.set(accountId, saved);
    unsavedSubmissions.delete(accountId);
    return { submission: saved, durable: true };
  } catch {
    const pending = memorySubmissions.get(accountId) ?? proposed;
    memorySubmissions.set(accountId, pending);
    unsavedSubmissions.add(accountId);
    return { submission: pending, durable: false };
  }
}

async function finishSubmission(
  accountId: string,
  key: string,
  clearEditableDraft: boolean,
) {
  const current = memorySubmissions.get(accountId);
  const matchesMemory = current?.idempotency_key === key;
  const wasUnsaved = unsavedSubmissions.has(accountId);
  const previousDraft = memoryDrafts.get(accountId);
  if (matchesMemory) {
    memorySubmissions.delete(accountId);
    unsavedSubmissions.delete(accountId);
  }

  try {
    const cleared = await transact<boolean>(
      clearEditableDraft ? [drafts, submissions] : [submissions],
      "readwrite",
      (tx, result) => {
        const store = tx.objectStore(submissions);
        const saved = store.get(accountId);
        saved.onsuccess = () => {
          const matches = saved.result?.idempotency_key === key;
          if (matches) store.delete(accountId);
          // A submit can have been sent before IndexedDB became available.
          const clearDraft =
            matches || (!saved.result && matchesMemory && wasUnsaved);
          if (clearDraft && clearEditableDraft) {
            tx.objectStore(drafts).delete(accountId);
          }
          result(clearDraft);
        };
      },
    );
    if (
      clearEditableDraft &&
      cleared &&
      memoryDrafts.get(accountId) === previousDraft
    ) {
      memoryDrafts.delete(accountId);
      unsavedDrafts.delete(accountId);
    }
    return true;
  } catch {
    if (
      clearEditableDraft &&
      matchesMemory &&
      memoryDrafts.get(accountId) === previousDraft
    ) {
      memoryDrafts.set(accountId, null);
      unsavedDrafts.add(accountId);
    }
    return false;
  }
}

export function clearPendingSubmission(accountId: string, key: string) {
  return finishSubmission(accountId, key, false);
}

export function completeSubmission(accountId: string, key: string) {
  return finishSubmission(accountId, key, true);
}
