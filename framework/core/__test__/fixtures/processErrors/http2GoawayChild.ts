/**
 * Child process for processErrorPolicy.test.ts.
 *
 * Installs the framework's real process handlers by constructing a router
 * (as every service does), then:
 *
 *  - 'goaway': a fake HTTP/2 server closes its session with GOAWAY(5)
 *    (STREAM_CLOSED) in the middle of the first request. The client session
 *    has NO 'error' listener, like the library connection that crashed
 *    studio-orchestrator on 2026-12-02, so Node raises
 *    ERR_HTTP2_SESSION_ERROR as an uncaught exception. The call must reject,
 *    the retry must succeed and the process must stay up.
 *  - 'bug': throws a TypeError; the process must exit 1.
 *  - 'flood': raises 21 ECONNRESET errors at once; the 21st must exit 1.
 */
import http2 from 'node:http2';
import { ForklaunchExpressLikeRouter } from '../../../src/http/router/expressLikeRouter';

delete process.env.NODE_ENV;
delete process.env.VITEST;

const log = (level: string) => (message: unknown) =>
  console.log(`${level} ${String(message)}`);
new ForklaunchExpressLikeRouter(
  '/' as never,
  {} as never,
  { use: () => undefined } as never,
  [] as never,
  {
    error: log('ERROR'),
    warn: log('WARN'),
    info: () => undefined,
    debug: () => undefined
  } as never,
  undefined
);

const mode = process.argv[2];

const exitAlive = (afterMs: number) =>
  setTimeout(() => {
    console.log('ALIVE');
    process.exit(0);
  }, afterMs);

if (mode === 'bug') {
  setTimeout(() => {
    throw new TypeError('programmer error');
  }, 10);
  exitAlive(1000);
} else if (mode === 'flood') {
  for (let i = 0; i < 21; i++) {
    setTimeout(() => {
      throw Object.assign(new Error(`read ECONNRESET ${i + 1}`), {
        code: 'ECONNRESET'
      });
    }, 10);
  }
  exitAlive(1000);
} else {
  let requests = 0;
  const server = http2.createServer();
  server.on('session', (session) => session.on('error', () => {}));
  server.on('stream', (stream: http2.ServerHttp2Stream) => {
    stream.on('error', () => {});
    requests += 1;
    if (requests === 1) {
      stream.respond({ ':status': 200 });
      stream.write('partial');
      setTimeout(() => {
        stream.session?.goaway(5);
        stream.session?.destroy();
      }, 20);
      return;
    }
    stream.respond({ ':status': 200 });
    stream.end('ok');
  });

  /** One call on a fresh session that, like the faulty library, has no 'error' listener. */
  const call = (port: number): Promise<string> =>
    new Promise((resolve, reject) => {
      const session = http2.connect(`http://127.0.0.1:${port}`);
      const stream = session.request({ ':path': '/' });
      let body = '';
      stream.setEncoding('utf8');
      stream.on('data', (chunk: string) => (body += chunk));
      stream.on('error', reject);
      stream.on('close', () => {
        if (stream.rstCode && stream.rstCode !== 0)
          reject(new Error(`stream reset ${stream.rstCode}`));
        else if (body !== 'ok') reject(new Error(`incomplete body: ${body}`));
        else {
          session.close();
          resolve(body);
        }
      });
      stream.end();
    });

  server.listen(0, '127.0.0.1', async () => {
    const { port } = server.address() as { port: number };
    for (let attempt = 1; attempt <= 3; attempt++) {
      try {
        const body = await call(port);
        console.log(`RESOLVED attempt=${attempt} body=${body}`);
        break;
      } catch (error) {
        console.log(`REJECTED attempt=${attempt} ${(error as Error).message}`);
      }
    }
    exitAlive(300);
  });
}
