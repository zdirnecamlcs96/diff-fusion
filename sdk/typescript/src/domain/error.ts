/**
 * Error categories for the sync cycle.
 *
 * Every error that flows through the orchestrator falls into exactly one
 * category. Each category drives a different recovery path:
 *
 * - `Transient` — retry with backoff (network, 5xx).
 * - `RateLimited` — the vendor said slow down; wait `retryAfterMs` when
 *   given, else back off.
 * - `StaleWrite` — restart the cycle; another actor moved first.
 * - `Conflict` — the resolver cannot decide; route to escalation.
 * - `Unsupported` — the adapter does not offer this operation; use the
 *   fallback.
 *
 * The categories are the interface. Never construct a bare error — use a
 * static constructor.
 */

export type SyncErrorKind = "Transient" | "StaleWrite" | "Conflict" | "RateLimited" | "Unsupported";

interface TransientFields {
  kind: "Transient";
}

interface StaleWriteFields {
  kind: "StaleWrite";
  system: string;
  expected: string | undefined;
}

interface ConflictFields {
  kind: "Conflict";
  paths: readonly string[];
}

interface RateLimitedFields {
  kind: "RateLimited";
  retryAfterMs: number | undefined;
}

interface UnsupportedFields {
  kind: "Unsupported";
}

type Fields =
  | TransientFields
  | StaleWriteFields
  | ConflictFields
  | RateLimitedFields
  | UnsupportedFields;

export class SyncError extends Error {
  readonly kind: SyncErrorKind;
  readonly system?: string;
  readonly expected?: string;
  readonly paths?: readonly string[];
  readonly retryAfterMs?: number;

  private constructor(message: string, fields: Fields) {
    super(message);
    this.name = "SyncError";
    this.kind = fields.kind;
    if (fields.kind === "StaleWrite") {
      this.system = fields.system;
      if (fields.expected !== undefined) {
        this.expected = fields.expected;
      }
    } else if (fields.kind === "Conflict") {
      this.paths = fields.paths;
    } else if (fields.kind === "RateLimited" && fields.retryAfterMs !== undefined) {
      this.retryAfterMs = fields.retryAfterMs;
    }
    if (
      typeof (Error as unknown as { captureStackTrace?: unknown }).captureStackTrace === "function"
    ) {
      (
        Error as unknown as { captureStackTrace: (t: object, c?: unknown) => void }
      ).captureStackTrace(this, SyncError);
    }
  }

  static transient(msg: string): SyncError {
    return new SyncError(`transient failure: ${msg}`, { kind: "Transient" });
  }

  static rateLimited(retryAfterMs?: number): SyncError {
    const shown = retryAfterMs === undefined ? "None" : `Some(${retryAfterMs})`;
    return new SyncError(`rate limited (retry_after_ms=${shown})`, {
      kind: "RateLimited",
      retryAfterMs,
    });
  }

  static unsupported(msg: string): SyncError {
    return new SyncError(`unsupported: ${msg}`, { kind: "Unsupported" });
  }

  static staleWrite(args: { system: string; message: string; expected?: string }): SyncError {
    const expectedDisplay =
      args.expected === undefined ? "None" : `Some(${JSON.stringify(args.expected)})`;
    const msg = `stale write: ${args.message} (system=${args.system}, expected_version=${expectedDisplay})`;
    return new SyncError(msg, {
      kind: "StaleWrite",
      system: args.system,
      expected: args.expected,
    });
  }

  static conflict(args: { paths: readonly string[] }): SyncError {
    const list = args.paths.map((p) => JSON.stringify(p)).join(", ");
    const msg = `unresolved conflict(s): [${list}]`;
    return new SyncError(msg, { kind: "Conflict", paths: args.paths });
  }
}
