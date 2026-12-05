import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import path from 'node:path';
import { Agent, fetch as undiciFetch } from 'undici';
import { describe, expect, it, vi } from 'vitest';
import {
  HTTP1_ONLY_AGENT_OPTIONS,
  useHttp1ForOutboundFetch
} from '../src/http/outboundHttp1';
import {
  createProcessErrorHandlers,
  isTransientNetworkError
} from '../src/http/telemetry/processErrorPolicy';

const withCode = (code: string, message = code) =>
  Object.assign(new Error(message), { code });

describe('isTransientNetworkError', () => {
  it('accepts broken-connection codes, HTTP/2 session errors included', () => {
    expect(
      isTransientNetworkError(
        withCode('ERR_HTTP2_SESSION_ERROR', 'Session closed with error code 5')
      )
    ).toBe(true);
    expect(isTransientNetworkError(withCode('ECONNRESET'))).toBe(true);
    expect(isTransientNetworkError(withCode('UND_ERR_SOCKET'))).toBe(true);
  });

  it('rejects programmer errors, misuse codes, non-Errors and wrapped causes', () => {
    expect(isTransientNetworkError(new TypeError('x is undefined'))).toBe(
      false
    );
    expect(isTransientNetworkError(withCode('ERR_HTTP2_INVALID_SESSION'))).toBe(
      false
    );
    expect(isTransientNetworkError(withCode('ERR_INVALID_ARG_TYPE'))).toBe(
      false
    );
    expect(isTransientNetworkError({ code: 'ECONNRESET' })).toBe(false);
    expect(isTransientNetworkError('ECONNRESET')).toBe(false);
    expect(
      isTransientNetworkError(
        new Error('wrapped', { cause: withCode('ECONNRESET') })
      )
    ).toBe(false);
  });
});

const setup = (maxPerWindow = 20) => {
  const logger = { error: vi.fn() };
  const exit = vi.fn();
  let clock = 0;
  const handlers = createProcessErrorHandlers(logger, {
    exit,
    now: () => clock,
    maxPerWindow,
    windowMs: 60_000
  });
  return { handlers, logger, exit, tick: (ms: number) => (clock += ms) };
};

describe('createProcessErrorHandlers', () => {
  it('logs a connection error with its stack and keeps running', () => {
    const { handlers, logger, exit } = setup();
    const error = withCode(
      'ERR_HTTP2_SESSION_ERROR',
      'Session closed with error code 5'
    );
    handlers.uncaughtException(error);
    expect(exit).not.toHaveBeenCalled();
    expect(logger.error).toHaveBeenCalledWith(
      expect.stringContaining(
        'Uncaught exception from a network connection (ERR_HTTP2_SESSION_ERROR); process kept alive'
      ),
      error
    );
  });

  it('treats a transient rejection the same way', () => {
    const { handlers, exit } = setup();
    handlers.unhandledRejection(withCode('ECONNRESET'));
    expect(exit).not.toHaveBeenCalled();
  });

  it('exits 1 on everything else, logging the error itself', () => {
    const { handlers, logger, exit } = setup();
    const bug = new TypeError('bug');
    handlers.uncaughtException(bug);
    expect(logger.error).toHaveBeenLastCalledWith(
      'Uncaught exception: TypeError: bug',
      bug
    );
    handlers.unhandledRejection('boom');
    expect(logger.error).toHaveBeenLastCalledWith('Unhandled rejection: boom');
    expect(exit).toHaveBeenCalledTimes(2);
    expect(exit).toHaveBeenCalledWith(1);
  });

  it('turns fatal when connection errors keep coming within a minute', () => {
    const { handlers, exit, tick } = setup(2);
    const error = withCode('ECONNRESET');
    handlers.uncaughtException(error);
    handlers.unhandledRejection(error);
    expect(exit).not.toHaveBeenCalled();
    handlers.uncaughtException(error);
    expect(exit).toHaveBeenCalledWith(1);
    exit.mockClear();
    tick(61_000);
    handlers.uncaughtException(error);
    expect(exit).not.toHaveBeenCalled();
  });
});

const tsxLoader = createRequire(__filename).resolve('tsx');
const run = (mode: string) =>
  spawnSync(
    process.execPath,
    [
      '--import',
      tsxLoader,
      path.join(__dirname, 'fixtures', 'processErrors', 'http2GoawayChild.ts'),
      mode
    ],
    {
      cwd: path.join(__dirname, '..'),
      encoding: 'utf8',
      timeout: 50_000,
      env: { ...process.env, NODE_ENV: '', VITEST: '' }
    }
  );

/**
 * Real process, the framework's own handlers, real HTTP/2. Loading the router
 * module in a fresh process takes several seconds, hence the timeout.
 */
describe(
  'the framework process handlers, in a real process',
  { timeout: 60_000 },
  () => {
    it('survive an HTTP/2 GOAWAY mid-request: the call rejects, the retry succeeds', () => {
      const child = run('goaway');
      expect(child.stdout).toContain(
        'REJECTED attempt=1 Session closed with error code 5'
      );
      expect(child.stdout).toContain(
        'ERROR Uncaught exception from a network connection (ERR_HTTP2_SESSION_ERROR); process kept alive'
      );
      expect(child.stdout).toContain('RESOLVED attempt=2 body=ok');
      expect(child.stdout).toContain('ALIVE');
      expect(child.status).toBe(0);
    });

    it('still exit on a TypeError', () => {
      const child = run('bug');
      expect(child.stdout).toContain(
        'ERROR Uncaught exception: TypeError: programmer error'
      );
      expect(child.stdout).not.toContain('ALIVE');
      expect(child.status).toBe(1);
    });

    it('exit when more than 20 connection errors arrive within a minute', () => {
      const child = run('flood');
      expect(child.stdout.match(/process kept alive/g)?.length ?? 0).toBe(20);
      expect(child.stdout).toContain(
        'more than 20 network connection errors within 60000 ms; exiting'
      );
      expect(child.stdout).not.toContain('ALIVE');
      expect(child.status).toBe(1);
    });
  }
);

describe('useHttp1ForOutboundFetch', () => {
  it('installs one HTTP/1.1-only agent as the global dispatcher', () => {
    const installed: unknown[] = [];
    const dispatcher = useHttp1ForOutboundFetch((d) => installed.push(d));
    expect(installed).toEqual([dispatcher]);
    expect(dispatcher).toBeInstanceOf(Agent);
    expect(HTTP1_ONLY_AGENT_OPTIONS).toEqual({ allowH2: false });
    void dispatcher.close();
  });

  it('a connection dropped mid-response rejects that call only; a retry succeeds', async () => {
    let requests = 0;
    const server = http.createServer((req, res) => {
      requests += 1;
      if (requests === 1) {
        res.writeHead(200, { 'content-length': '100' });
        res.write('partial');
        setTimeout(() => req.socket.destroy(), 20);
        return;
      }
      res.end('ok');
    });
    await new Promise<void>((resolve) =>
      server.listen(0, '127.0.0.1', resolve)
    );
    const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
    let dispatcher: Agent | undefined;
    useHttp1ForOutboundFetch((d) => (dispatcher = d as Agent));
    const attempts: string[] = [];
    for (let attempt = 1; attempt <= 3; attempt++) {
      try {
        const res = await undiciFetch(url, { dispatcher });
        attempts.push(`ok ${await res.text()}`);
        break;
      } catch (error) {
        attempts.push(`rejected ${(error as Error).message}`);
      }
    }
    expect(attempts[0]).toMatch(/^rejected /);
    expect(attempts[1]).toBe('ok ok');
    await dispatcher?.close();
    await new Promise<void>((resolve) => server.close(() => resolve()));
  });
});
