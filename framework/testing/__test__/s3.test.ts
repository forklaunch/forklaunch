import { StartedTestContainer } from 'testcontainers';
import { MINIO_IMAGE, TestContainerManager } from '../src/containers';
import { setupTestEnvironment } from '../src/environment';
import { BlueprintTestHarness } from '../src/harness';

/** The S3 variables setupTestEnvironment writes, so each test starts clean. */
const S3_VARS = ['S3_URL', 'S3_ENDPOINT', 'S3_BUCKET'] as const;

describe('S3 test container', () => {
  const containers = new TestContainerManager();
  let minio: StartedTestContainer;
  const saved: Record<string, string | undefined> = {};

  beforeAll(async () => {
    for (const name of S3_VARS) saved[name] = process.env[name];
    minio = await containers.setupS3Container({
      defaultBucket: 'orders-bucket'
    });
  }, 240_000);

  afterAll(async () => {
    for (const name of S3_VARS) {
      if (saved[name] === undefined) delete process.env[name];
      else process.env[name] = saved[name];
    }
    await containers.cleanup();
  }, 60_000);

  it('runs the MinIO image generated docker-compose files use', () => {
    expect(MINIO_IMAGE).toMatch(
      /^cgr\.dev\/chainguard\/minio@sha256:[0-9a-f]{64}$/
    );
  });

  it('is ready to serve when setup returns', async () => {
    const url = `http://${minio.getHost()}:${minio.getMappedPort(9000)}`;
    expect((await fetch(`${url}/minio/health/ready`)).status).toBe(200);
  });

  it('creates the requested bucket', async () => {
    const listed = await minio.exec(['mc', 'ls', 'local/orders-bucket']);
    expect(listed.exitCode).toBe(0);
  });

  it('points S3_URL, which generated apps read, at the container', () => {
    setupTestEnvironment({
      database: null,
      s3: minio,
      s3Bucket: 'orders-bucket'
    });
    const url = `http://${minio.getHost()}:${minio.getMappedPort(9000)}`;
    expect(process.env.S3_URL).toBe(url);
    expect(process.env.S3_ENDPOINT).toBe(url);
    expect(process.env.S3_BUCKET).toBe('orders-bucket');
  });

  it('names test-bucket when no bucket is given', () => {
    setupTestEnvironment({ database: null, s3: minio });
    expect(process.env.S3_BUCKET).toBe('test-bucket');
  });
});

describe('BlueprintTestHarness with needsS3', () => {
  const saved: Record<string, string | undefined> = {};
  let harness: BlueprintTestHarness;

  beforeAll(() => {
    for (const name of S3_VARS) saved[name] = process.env[name];
  });

  afterAll(async () => {
    await harness?.cleanup();
    for (const name of S3_VARS) {
      if (saved[name] === undefined) delete process.env[name];
      else process.env[name] = saved[name];
    }
  }, 60_000);

  it('creates the s3Bucket it names and points the app at it', async () => {
    harness = new BlueprintTestHarness({
      needsS3: true,
      s3Bucket: 'harness-bucket'
    });
    const { s3Container } = await harness.setup();
    if (!s3Container) throw new Error('the harness started no S3 container');

    const url = `http://${s3Container.getHost()}:${s3Container.getMappedPort(9000)}`;
    expect(process.env.S3_URL).toBe(url);
    expect(process.env.S3_BUCKET).toBe('harness-bucket');
    const listed = await s3Container.exec(['mc', 'ls', 'local/harness-bucket']);
    expect(listed.exitCode).toBe(0);
  }, 240_000);
});
