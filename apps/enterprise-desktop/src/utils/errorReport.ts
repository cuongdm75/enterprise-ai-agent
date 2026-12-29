export interface NonFatalErrorRecord {
  scope: string;
  message: string;
  timestamp: string;
}

const MAX_RECORDS = 50;
const records: NonFatalErrorRecord[] = [];
const listeners = new Set<(record: NonFatalErrorRecord) => void>();

function formatError(err: unknown): string {
  if (err instanceof Error) return err.message || err.name;
  if (typeof err === "string") return err;
  try {
    return JSON.stringify(err);
  } catch {
    return String(err);
  }
}

/**
 * Records a non-fatal runtime error in a bounded in-memory ring buffer and
 * notifies optional subscribers without emitting console.* noise.
 */
export function reportNonFatalError(scope: string, err: unknown): NonFatalErrorRecord {
  const record: NonFatalErrorRecord = {
    scope,
    message: formatError(err),
    timestamp: new Date().toISOString(),
  };
  records.push(record);
  if (records.length > MAX_RECORDS) {
    records.shift();
  }
  listeners.forEach((listener) => {
    try {
      listener(record);
    } catch {
      // Listener errors must never crash callers.
    }
  });
  return record;
}

export function getRecentNonFatalErrors(): NonFatalErrorRecord[] {
  return [...records];
}

export function clearNonFatalErrors(): void {
  records.length = 0;
}

export function subscribeNonFatalErrors(
  listener: (record: NonFatalErrorRecord) => void,
): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
