import type { MetricsDefinition } from '../http/types/openTelemetryCollector.types';
import type { OpenTelemetryCollector } from '../http/telemetry/openTelemetryCollector';
import type { RetentionService } from './retentionService';

/** A one-shot run that has not finished after this long is stopped. */
export const DEFAULT_RETENTION_TIMEOUT_MS = 30 * 60 * 1000;
/** How long `close` may take before the process exits anyway. */
export const DEFAULT_RETENTION_CLOSE_TIMEOUT_MS = 5_000;

/** Exit codes: 0 clean, 1 enforcement errors or a fatal error, 2 timed out. */
export const RETENTION_EXIT_CODES = { ok: 0, failed: 1, timedOut: 2 } as const;

export type RunRetentionEnforcementOptions = {
  /**
   * Releases what keeps the process alive (ORM pool, cache client), e.g.
   * `() => ci.resolve(tokens.Orm).close()`. Optional: the process exits
   * either way. Bounded by `closeTimeoutMs`; a failure is logged, not fatal.
   */
  close?: () => unknown;
  /** Hard limit for the whole run. Default 30 minutes. */
  timeoutMs?: number;
  /** Hard limit for `close`. Default 5 seconds. */
  closeTimeoutMs?: number;
  /** Injected in tests; defaults to `process.exit`. */
  exit?: (code: number) => void;
};

/**
 * Shared retention enforcement runner.
 * Designed to be called from a one-shot script (ECS RunTask / cron).
 *
 * The process ALWAYS exits: on success, on enforcement errors, on a thrown
 * error, and after `timeoutMs` if enforcement hangs. A scheduled job that
 * never exits keeps its task running, and the scheduler starts another one
 * the next day (2026-11: tasks piled up for 11 days in production because
 * open database and Redis connections kept Node alive after the work was done).
 *
 * @example
 * ```ts
 * import { ci, tokens } from '../bootstrapper';
 * import { runRetentionEnforcement } from '@myapp/core';
 *
 * runRetentionEnforcement(
 *   ci.resolve(tokens.RetentionService),
 *   ci.resolve(tokens.OtelCollector),
 *   { close: () => ci.resolve(tokens.Orm).close() }
 * );
 * ```
 */
export async function runRetentionEnforcement<
  AppliedMetricsDefinition extends MetricsDefinition = MetricsDefinition
>(
  retentionService: RetentionService<AppliedMetricsDefinition>,
  otel: OpenTelemetryCollector<AppliedMetricsDefinition>,
  options: RunRetentionEnforcementOptions = {}
): Promise<void> {
  const exit = options.exit ?? ((code: number) => process.exit(code));
  const timeoutMs = options.timeoutMs ?? DEFAULT_RETENTION_TIMEOUT_MS;
  const closeTimeoutMs =
    options.closeTimeoutMs ?? DEFAULT_RETENTION_CLOSE_TIMEOUT_MS;
  const dryRun = process.argv.includes('--dry-run');

  // Armed first, unref'd so it never holds the process open by itself.
  const watchdog = setTimeout(() => {
    otel.error('[RetentionEnforcement] Timed out; exiting', { timeoutMs });
    exit(RETENTION_EXIT_CODES.timedOut);
  }, timeoutMs);
  watchdog.unref?.();

  let code: number = RETENTION_EXIT_CODES.failed;
  try {
    otel.info('[RetentionEnforcement] Starting', { dryRun });

    const result = await retentionService.enforce({ dryRun });

    otel.info('[RetentionEnforcement] Complete', {
      processed: result.processed,
      deleted: result.deleted,
      anonymized: result.anonymized,
      errors: result.errors,
      durationMs: result.durationMs
    });

    if (result.errors > 0) {
      otel.warn('[RetentionEnforcement] Completed with errors', {
        errors: result.errors,
        byEntity: result.byEntity
      });
      code = RETENTION_EXIT_CODES.failed;
    } else {
      code = RETENTION_EXIT_CODES.ok;
    }
  } catch (error) {
    otel.error('[RetentionEnforcement] Fatal error', {
      error: error instanceof Error ? error.message : String(error)
    });
    code = RETENTION_EXIT_CODES.failed;
  } finally {
    if (options.close) {
      await closeWithin(options.close, closeTimeoutMs, otel);
    }
    clearTimeout(watchdog);
    exit(code);
  }
}

async function closeWithin<AppliedMetricsDefinition extends MetricsDefinition>(
  close: () => unknown,
  ms: number,
  otel: OpenTelemetryCollector<AppliedMetricsDefinition>
): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timedOut = new Promise<'timeout'>((resolve) => {
    timer = setTimeout(() => resolve('timeout'), ms);
    timer.unref?.();
  });
  try {
    const outcome = await Promise.race([
      Promise.resolve().then(close),
      timedOut
    ]);
    if (outcome === 'timeout') {
      otel.warn('[RetentionEnforcement] Close timed out; exiting anyway', {
        closeTimeoutMs: ms
      });
    }
  } catch (error) {
    otel.warn('[RetentionEnforcement] Close failed; exiting anyway', {
      error: error instanceof Error ? error.message : String(error)
    });
  } finally {
    if (timer) clearTimeout(timer);
  }
}
