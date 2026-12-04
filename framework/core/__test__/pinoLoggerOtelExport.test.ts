import { NodeSDK } from '@opentelemetry/sdk-node';
import {
  InMemoryLogRecordExporter,
  SimpleLogRecordProcessor
} from '@opentelemetry/sdk-logs';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import { logger } from '../src/http/telemetry/pinoLogger';

/**
 * A log line written through PinoLogger must reach the logger provider that
 * NodeSDK registers. The SDK registers it on `@opentelemetry/api`'s `logs`
 * global; PinoLogger once emitted through `@opentelemetry/api-logs`, which
 * keeps a separate global, so every record went to a no-op logger and no
 * TypeScript service's logs ever left the process, while its traces and
 * metrics did.
 */
describe('PinoLogger and the OpenTelemetry SDK', () => {
  const exporter = new InMemoryLogRecordExporter();
  let sdk: NodeSDK;

  beforeAll(() => {
    vi.spyOn(console, 'log').mockImplementation(() => {});
    sdk = new NodeSDK({
      logRecordProcessors: [new SimpleLogRecordProcessor({ exporter })],
      instrumentations: []
    });
    sdk.start();
  });

  afterAll(async () => {
    await sdk.shutdown();
    vi.restoreAllMocks();
  });

  it('delivers a record to the provider NodeSDK registered', async () => {
    logger('info').info('reaches the exporter', { 'test.marker': 'pino' });

    await vi.waitFor(() =>
      expect(exporter.getFinishedLogRecords().length).toBeGreaterThan(0)
    );
    const record = exporter
      .getFinishedLogRecords()
      .find((r) => r.attributes['test.marker'] === 'pino');
    expect(record).toBeDefined();
    expect(String(record!.body)).toContain('reaches the exporter');
    expect(record!.severityText).toBe('info');
  });
});
