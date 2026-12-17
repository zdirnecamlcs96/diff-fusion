/**
 * `RateLimiter` (plan § 3.2): the batch orchestrator calls `acquire` before
 * every request to a system. `TokenBucketRateLimiter` is the default.
 */

/** Requests per second and burst size for one system. */
export interface RateLimit {
  readonly requestsPerSecond: number;
  readonly burst: number;
}

export interface RateLimiter {
  /** Resolve when `system` may receive a request costing `cost` tokens. */
  acquire(system: string, cost: number): Promise<void>;
}

/** The time source the batch orchestrator and the limiter share. */
export interface BatchClock {
  nowMs(): number;
  sleep(ms: number): Promise<void>;
}

/**
 * One token bucket per system with a configured limit; other systems are
 * not limited. A request takes its tokens at once (the balance may go
 * negative) and then waits until the balance is back to zero, so concurrent
 * callers queue in order without a lock.
 */
export class TokenBucketRateLimiter implements RateLimiter {
  private readonly buckets = new Map<string, { tokens: number; atMs: number }>();

  constructor(
    private readonly limits: Readonly<Record<string, RateLimit>>,
    private readonly clock: BatchClock,
  ) {}

  async acquire(system: string, cost: number): Promise<void> {
    const limit = this.limits[system];
    if (limit === undefined) return;
    const now = this.clock.nowMs();
    const b = this.buckets.get(system) ?? { tokens: limit.burst, atMs: now };
    b.tokens = Math.min(limit.burst, b.tokens + ((now - b.atMs) * limit.requestsPerSecond) / 1000);
    b.atMs = now;
    b.tokens -= cost;
    this.buckets.set(system, b);
    if (b.tokens < 0) await this.clock.sleep(Math.ceil((-b.tokens * 1000) / limit.requestsPerSecond));
  }
}
