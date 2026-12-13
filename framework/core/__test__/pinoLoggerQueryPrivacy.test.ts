import { logs, trace } from '@opentelemetry/api';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { logger } from '../src/http/telemetry/pinoLogger';

// Keep both the console transport and the OpenTelemetry sink in memory.
vi.mock('pino', () => ({
  default: Object.assign(() => ({ info: vi.fn() }), {
    stdTimeFunctions: { isoTime: vi.fn() }
  })
}));

describe('PinoLogger span enrichment', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it.each(['url.query', 'url.full', 'http.url', 'http.target'])(
    'omits inherited %s while retaining route and trace context',
    (attribute) => {
      const emit = vi.fn();
      vi.spyOn(logs, 'getLogger').mockReturnValue({
        enabled: () => true,
        emit
      });
      const ids = {
        traceId: '1'.repeat(32),
        spanId: '2'.repeat(16),
        traceFlags: 1
      };
      const marker = 'synthetic-query-value';
      const attributes = Object.freeze({
        [attribute]: `/documents?q=${marker}`,
        'http.route': '/documents'
      });
      const span = Object.assign(trace.wrapSpanContext(ids), { attributes });
      vi.spyOn(trace, 'getActiveSpan').mockReturnValue(span);

      logger('info').info({ correlationId: 'example-id' }, 'request complete');

      expect(emit).toHaveBeenCalledTimes(1);
      const [record] = emit.mock.calls[0];
      expect(record.attributes).toMatchObject({
        'http.route': '/documents',
        correlationId: 'example-id',
        trace_id: ids.traceId,
        span_id: ids.spanId,
        trace_flags: ids.traceFlags
      });
      expect(record.attributes[attribute]).toBeUndefined();
      expect(JSON.stringify(record)).not.toContain(marker);
      expect(span.attributes[attribute]).toContain(marker);
    }
  );
});
