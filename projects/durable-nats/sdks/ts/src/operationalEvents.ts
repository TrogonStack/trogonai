export const DEFAULT_WORKER_EVENT_QUEUE_CAPACITY = 1024;

export type WorkerHandlerOutcome =
  | "completed"
  | "failed"
  | "suspended"
  | "released"
  | "lost_ownership";

export type WorkerOwnershipLossReason = "lease_conflict";

export type WorkerResumeKind = "immediate" | "redelivery";

export type WorkerOperationalEvent =
  | { readonly name: "handler_admitted"; readonly unit: "count" }
  | {
      readonly name: "handler_finished";
      readonly unit: "count";
      readonly outcome: WorkerHandlerOutcome;
    }
  | {
      readonly name: "replay_performed";
      readonly unit: "count";
      readonly recordedSteps: number;
      readonly matched: boolean;
    }
  | {
      readonly name: "wait_latency";
      readonly unit: "ms";
      readonly waitMs: number;
      readonly resume: WorkerResumeKind;
    }
  | {
      readonly name: "ownership_lost";
      readonly unit: "count";
      readonly reason: WorkerOwnershipLossReason;
    };

export type WorkerOperationalEventObserver = (
  event: WorkerOperationalEvent,
) => unknown;

export type WorkerOperationalEventsOption =
  | WorkerOperationalEventObserver
  | readonly WorkerOperationalEventObserver[];

export interface WorkerOperationalEventStats {
  readonly dropped: number;
  readonly failed: number;
}

export class WorkerOperationalEventDispatcher {
  private readonly observers: readonly WorkerOperationalEventObserver[];
  private readonly capacity: number;
  private readonly queue: WorkerOperationalEvent[] = [];
  private accepting = true;
  private draining = false;
  private scheduled: ReturnType<typeof setImmediate> | undefined;
  private dropped = 0;
  private failed = 0;

  constructor(
    observers: WorkerOperationalEventsOption,
    capacity: number = DEFAULT_WORKER_EVENT_QUEUE_CAPACITY,
  ) {
    this.observers = typeof observers === "function" ? [observers] : [...observers];
    if (Number.isFinite(capacity)) {
      this.capacity = Math.max(1, Math.floor(capacity));
    } else {
      this.capacity = DEFAULT_WORKER_EVENT_QUEUE_CAPACITY;
    }
  }

  emit(event: WorkerOperationalEvent): void {
    if (!this.accepting) {
      this.dropped += 1;
      return;
    }
    if (this.observers.length === 0) {
      return;
    }
    if (this.queue.length >= this.capacity) {
      this.dropped += 1;
      return;
    }

    this.queue.push(Object.freeze(event));
    this.schedule();
  }

  stats(): WorkerOperationalEventStats {
    return { dropped: this.dropped, failed: this.failed };
  }

  shutdown(): void {
    this.accepting = false;
    this.dropped += this.queue.length;
    this.queue.length = 0;
    this.clearScheduled();
  }

  private schedule(): void {
    if (this.scheduled !== undefined) {
      return;
    }
    if (this.draining) {
      return;
    }

    this.scheduled = setImmediate(() => {
      this.scheduled = undefined;
      void this.drain();
    });
  }

  private clearScheduled(): void {
    if (this.scheduled === undefined) {
      return;
    }

    clearImmediate(this.scheduled);
    this.scheduled = undefined;
  }

  private async drain(): Promise<void> {
    if (this.draining) {
      return;
    }

    this.draining = true;
    try {
      while (this.queue.length > 0) {
        const event = this.queue.shift()!;
        for (const observer of this.observers) {
          try {
            await observer(event);
          } catch {
            this.failed += 1;
          }
        }
      }
    } finally {
      this.draining = false;
    }
  }
}
