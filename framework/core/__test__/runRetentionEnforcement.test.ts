import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  RETENTION_EXIT_CODES,
  runRetentionEnforcement
} from '../src/services/runRetentionEnforcement';
import type { RetentionService } from '../src/services/retentionService';
import type { OpenTelemetryCollector } from '../src/http/telemetry/openTelemetryCollector';
import type { MetricsDefinition } from '../src/http/types/openTelemetryCollector.types';

/**
 * A scheduled retention job that never exits keeps its task running, and the
 * scheduler starts another one every day. These tests pin the rule that the
 * runner always reaches `exit`, whatever enforcement does.
 */
function otelStub() {
  return {
    info: vi.fn(),
    warn: vi.fn(),
    error: vi.fn(),
    debug: vi.fn()
  } as unknown as OpenTelemetryCollector<MetricsDefinition> & {
    info: ReturnType<typeof vi.fn>;
    warn: ReturnType<typeof vi.fn>;
    error: ReturnType<typeof vi.fn>;
  };
}

function serviceReturning(enforce: () => Promise<unknown>): RetentionService {
  return { enforce } as unknown as RetentionService;
}

const clean = {
  processed: 3,
  deleted: 1,
  anonymized: 2,
  errors: 0,
  byEntity: {},
  durationMs: 5
};

describe('runRetentionEnforcement always exits', () => {
  beforeEach(() => {
    vi.useRealTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('exits 0 after a clean run, and closes first', async () => {
    const exit = vi.fn();
    const order: string[] = [];
    const close = vi.fn(() => {
      order.push('close');
    });
    exit.mockImplementation(() => order.push('exit'));

    await runRetentionEnforcement(
      serviceReturning(async () => clean),
      otelStub(),
      { exit, close }
    );

    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.ok);
    expect(close).toHaveBeenCalledOnce();
    expect(order).toEqual(['close', 'exit']);
  });

  it('exits 1 when enforcement reports errors', async () => {
    const exit = vi.fn();
    await runRetentionEnforcement(
      serviceReturning(async () => ({ ...clean, errors: 2 })),
      otelStub(),
      { exit }
    );
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.failed);
  });

  it('exits 1 when enforcement throws, instead of leaving the process up', async () => {
    const exit = vi.fn();
    const otel = otelStub();
    await runRetentionEnforcement(
      serviceReturning(async () => {
        throw new Error('db down');
      }),
      otel,
      { exit }
    );
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.failed);
    expect(otel.error).toHaveBeenCalledWith(
      '[RetentionEnforcement] Fatal error',
      { error: 'db down' }
    );
  });

  it('still exits when close throws', async () => {
    const exit = vi.fn();
    await runRetentionEnforcement(
      serviceReturning(async () => clean),
      otelStub(),
      {
        exit,
        close: () => {
          throw new Error('pool already closed');
        }
      }
    );
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.ok);
  });

  it('does not wait on a close that never settles', async () => {
    const exit = vi.fn();
    const otel = otelStub();
    await runRetentionEnforcement(
      serviceReturning(async () => clean),
      otel,
      {
        exit,
        close: () => new Promise(() => {}),
        closeTimeoutMs: 20
      }
    );
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.ok);
    expect(otel.warn).toHaveBeenCalledWith(
      '[RetentionEnforcement] Close timed out; exiting anyway',
      { closeTimeoutMs: 20 }
    );
  });

  it('exits 2 when enforcement hangs past the timeout', async () => {
    vi.useFakeTimers();
    const exit = vi.fn();
    const otel = otelStub();
    void runRetentionEnforcement(
      serviceReturning(() => new Promise(() => {})),
      otel,
      { exit, timeoutMs: 1_000 }
    );

    await vi.advanceTimersByTimeAsync(999);
    expect(exit).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.timedOut);
    expect(otel.error).toHaveBeenCalledWith(
      '[RetentionEnforcement] Timed out; exiting',
      { timeoutMs: 1_000 }
    );
  });

  it('defaults to a 30 minute watchdog', async () => {
    vi.useFakeTimers();
    const exit = vi.fn();
    void runRetentionEnforcement(
      serviceReturning(() => new Promise(() => {})),
      otelStub(),
      { exit }
    );
    await vi.advanceTimersByTimeAsync(30 * 60 * 1000 - 1);
    expect(exit).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(exit).toHaveBeenCalledWith(RETENTION_EXIT_CODES.timedOut);
  });
});
