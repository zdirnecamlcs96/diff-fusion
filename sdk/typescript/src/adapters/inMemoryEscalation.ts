/**
 * In-memory `EscalationQueue` — reference impl used by tests and the default
 * `SyncEngine` configuration.
 *
 * Not durable. Production deployments implement the interface against a
 * durable store (Postgres, SQS, etc.) so items survive a restart.
 *
 * Node's event loop handles ordering; no lock needed around the backing
 * array.
 */

import type { JsonValue } from "../domain/types.js";
import {
  EscalationError,
  type EscalationItem,
  type EscalationKey,
  type EscalationQueue,
  sameEscalationKey,
} from "../ports/escalation.js";

export class InMemoryEscalationQueue implements EscalationQueue {
  private readonly items: EscalationItem[] = [];

  async upsert(item: EscalationItem): Promise<void> {
    const i = this.items.findIndex((x) => sameEscalationKey(x.key(), item.key()));
    if (i < 0) this.items.push(item);
    else if (this.items[i]!.valuesHash !== item.valuesHash) this.items[i] = item;
  }

  async len(): Promise<number> {
    return this.items.length;
  }

  async isEmpty(): Promise<boolean> {
    return this.items.length === 0;
  }

  async openFor(entityType: string, canonicalId: string): Promise<EscalationItem[]> {
    return this.items.filter((x) => x.entityType === entityType && x.canonicalId === canonicalId);
  }

  async resolve(key: EscalationKey, chosen: JsonValue): Promise<void> {
    const item = this.items.find((x) => sameEscalationKey(x.key(), key));
    if (item === undefined) throw new EscalationError(`no escalation for ${JSON.stringify(key)}`);
    item.resolution = chosen;
  }

  async remove(key: EscalationKey): Promise<void> {
    const i = this.items.findIndex((x) => sameEscalationKey(x.key(), key));
    if (i >= 0) this.items.splice(i, 1);
  }

  /** Snapshot the queue — tests use this to assert what was escalated. */
  snapshot(): readonly EscalationItem[] {
    // Defensive copy: callers can't mutate our backing array.
    return this.items.slice();
  }
}
