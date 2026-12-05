import { OpenTelemetryCollector } from '@forklaunch/core/http';
import { SchemaValidator, string } from '@forklaunch/validator/zod';
import { Server } from 'http';
import { forklaunchExpress, forklaunchRouter } from '../index';

const zodSchemaValidator = SchemaValidator();
const openTelemetryCollector = new OpenTelemetryCollector('test');

const PORT = 6483;
const HOST = `http://localhost:${PORT}`;

// A string body must go out with the content type its contract declares. Before
// this, every string was forced to text/plain, so a page declared as text/html
// rendered in browsers as source code.
describe('declared response content types for string bodies', () => {
  let server: Server;

  const app = forklaunchExpress(zodSchemaValidator, openTelemetryCollector);
  const router = forklaunchRouter(
    '/page',
    zodSchemaValidator,
    openTelemetryCollector
  );

  beforeAll(async () => {
    router.get(
      '/html',
      {
        name: 'GetHtml',
        access: 'public',
        summary: 'string body declared as text/html',
        responses: { 200: { text: string, contentType: 'text/html' } }
      },
      (_req, res) => {
        res.status(200).send('<!doctype html><title>t</title>');
      }
    );
    router.get(
      '/css',
      {
        name: 'GetCss',
        access: 'public',
        summary: 'string body declared as text/css',
        responses: { 200: { text: string, contentType: 'text/css' } }
      },
      (_req, res) => {
        res.status(200).send('body{}');
      }
    );
    router.get(
      '/js',
      {
        name: 'GetJs',
        access: 'public',
        summary: 'string body declared as text/javascript',
        responses: { 200: { text: string, contentType: 'text/javascript' } }
      },
      (_req, res) => {
        res.status(200).send('void 0;');
      }
    );
    router.get(
      '/plain',
      {
        name: 'GetPlain',
        access: 'public',
        summary: 'string body with no declared type',
        responses: { 200: string }
      },
      (_req, res) => {
        res.status(200).send('plain');
      }
    );
    router.get(
      '/json-string',
      {
        name: 'JsonString',
        access: 'public',
        summary: 'string sent from a JSON-declared response',
        responses: { 200: { json: { ok: string } } }
      },
      (_req, res) => {
        // Deliberately off-contract: a string where JSON is declared.
        (res.status(200) as unknown as { send(body: string): void }).send(
          'not json'
        );
      }
    );
    app.use(router);
    await new Promise<void>((resolve) => {
      server = app.internal.listen(PORT, () => resolve());
    });
  });

  afterAll(() => {
    server?.close();
  });

  const contentTypeOf = async (path: string) => {
    const response = await fetch(`${HOST}/page${path}`);
    expect(response.status).toBe(200);
    return response.headers.get('content-type') ?? '';
  };

  it('sends text/html when the contract declares it', async () => {
    expect(await contentTypeOf('/html')).toMatch(/^text\/html/);
  });

  it('sends text/css when the contract declares it', async () => {
    expect(await contentTypeOf('/css')).toMatch(/^text\/css/);
  });

  it('sends text/javascript when the contract declares it', async () => {
    expect(await contentTypeOf('/js')).toMatch(/^text\/javascript/);
  });

  it('keeps text/plain for an undeclared text body', async () => {
    expect(await contentTypeOf('/plain')).toMatch(/^text\/plain/);
  });

  it('keeps text/plain for a string from a JSON-declared response', async () => {
    const response = await fetch(`${HOST}/page/json-string`);
    expect(response.headers.get('content-type') ?? '').toMatch(/^text\/plain/);
  });
});
