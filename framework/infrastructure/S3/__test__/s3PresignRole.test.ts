import { S3Client } from '@aws-sdk/client-s3';
import { STSClient } from '@aws-sdk/client-sts';
import { OpenTelemetryCollector } from '@forklaunch/core/http';
import { FieldEncryptor } from '@forklaunch/core/persistence';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { S3ObjectStore } from '../index';

// Links are signed locally; nothing here reaches AWS. The "service" client
// carries the task role's stand-in keys, the STS stub hands out the signing
// role's, and each test reads which access key a link was signed with.
const SERVICE_KEY = 'AKIASERVICEROLE00000';
const SIGNER_KEY = 'ASIASIGNERROLE000000';

function sts(
  responses: Array<() => unknown>
): STSClient & { calls: Array<Record<string, unknown>> } {
  const calls: Array<Record<string, unknown>> = [];
  let i = 0;
  return {
    calls,
    send: vi.fn(async (command: { input: Record<string, unknown> }) => {
      calls.push(command.input);
      const next = responses[Math.min(i, responses.length - 1)];
      i += 1;
      return next();
    })
  } as unknown as STSClient & { calls: Array<Record<string, unknown>> };
}

function credentials(key: string, secondsLeft: number) {
  return {
    Credentials: {
      AccessKeyId: key,
      SecretAccessKey: 'signer-secret',
      SessionToken: `token-for-${key}`,
      Expiration: new Date(Date.now() + secondsLeft * 1000)
    }
  };
}

function makeStore(options: {
  presignRoleArn?: string;
  stsClient?: STSClient;
  endpoint?: string;
}) {
  const otel = new OpenTelemetryCollector('test');
  const warn = vi.spyOn(otel, 'warn');
  const store = new S3ObjectStore(
    otel,
    {
      bucket: 'app-bucket',
      clientConfig: {
        region: 'us-west-2',
        ...(options.endpoint
          ? { endpoint: options.endpoint, forcePathStyle: true }
          : {}),
        credentials: {
          accessKeyId: SERVICE_KEY,
          secretAccessKey: 'service-secret'
        }
      },
      presignRoleArn: options.presignRoleArn,
      stsClient: options.stsClient,
      presignSessionName: 'svc-presign'
    },
    { enabled: false, level: 'info' },
    { encryptor: new FieldEncryptor('test-encryption-key-for-s3-tests') }
  );
  return { store, warn };
}

const ROLE = 'arn:aws:iam::111111111111:role/app-bucket-presign';

describe('presigned links signed by the presign role', () => {
  afterEach(() => vi.restoreAllMocks());

  it('signs downloads with the assumed role, not the service credentials', async () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({ presignRoleArn: ROLE, stsClient: stub });
    const url = await store.presignDownload('report.pdf');
    expect(url).toContain(SIGNER_KEY);
    expect(url).not.toContain(SERVICE_KEY);
    expect(url).toContain('X-Amz-Security-Token');
    expect(stub.calls[0]).toMatchObject({
      RoleArn: ROLE,
      RoleSessionName: 'svc-presign',
      DurationSeconds: 3600
    });
  });

  it('signs upload forms with the assumed role', async () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({ presignRoleArn: ROLE, stsClient: stub });
    // The store would otherwise HeadBucket on first use.
    (store as unknown as { initialized: boolean }).initialized = true;
    const upload = await store.presignUpload('in/a.png', {
      contentType: 'image/png',
      maxBytes: 1024
    });
    expect(upload.fields['X-Amz-Credential']).toContain(SIGNER_KEY);
    expect(upload.fields['X-Amz-Security-Token']).toBe(
      `token-for-${SIGNER_KEY}`
    );
  });

  it('reuses one session across links', async () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({ presignRoleArn: ROLE, stsClient: stub });
    await Promise.all([
      store.presignDownload('a'),
      store.presignDownload('b'),
      store.presignDownload('c')
    ]);
    await store.presignDownload('d');
    expect(stub.calls).toHaveLength(1);
  });

  it('assumes the role again when the session would end before a new link', async () => {
    // 200s left: too short for a 300s download link plus the margin.
    const stub = sts([
      () => credentials('ASIAEXPIRINGSOON0000', 200),
      () => credentials(SIGNER_KEY, 3600)
    ]);
    const { store } = makeStore({ presignRoleArn: ROLE, stsClient: stub });
    await store.presignDownload('first', { expiresIn: 60 });
    const url = await store.presignDownload('second');
    expect(stub.calls).toHaveLength(2);
    expect(url).toContain(SIGNER_KEY);
  });

  it('falls back to the service credentials, with a warning, when AssumeRole fails', async () => {
    const stub = sts([
      () => {
        throw new Error('AccessDenied');
      }
    ]);
    const { store, warn } = makeStore({
      presignRoleArn: ROLE,
      stsClient: stub
    });
    const url = await store.presignDownload('report.pdf');
    expect(url).toContain(SERVICE_KEY);
    expect(warn).toHaveBeenCalledWith(
      expect.stringContaining('Could not assume the presign role'),
      expect.objectContaining({ presignRoleArn: ROLE, error: 'AccessDenied' })
    );
  });

  it('stops trying the role for a while after it fails, then tries again', async () => {
    const stub = sts([
      () => {
        throw new Error('connect ETIMEDOUT');
      },
      () => credentials(SIGNER_KEY, 3600)
    ]);
    const { store, warn } = makeStore({
      presignRoleArn: ROLE,
      stsClient: stub
    });
    vi.useFakeTimers({ now: new Date(), toFake: ['Date'] });
    try {
      expect(await store.presignDownload('a')).toContain(SERVICE_KEY);
      expect(await store.presignDownload('b')).toContain(SERVICE_KEY);
      // One attempt and one warning, not one per link.
      expect(stub.calls).toHaveLength(1);
      expect(warn).toHaveBeenCalledTimes(1);
      vi.setSystemTime(Date.now() + 301_000);
      expect(await store.presignDownload('c')).toContain(SIGNER_KEY);
      expect(stub.calls).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('signs with the service credentials when no role is configured', async () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({ stsClient: stub });
    const url = await store.presignDownload('report.pdf');
    expect(url).toContain(SERVICE_KEY);
    expect(stub.calls).toHaveLength(0);
  });

  it('ignores the role against a custom endpoint (MinIO has no STS)', async () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({
      presignRoleArn: ROLE,
      stsClient: stub,
      endpoint: 'http://localhost:9000'
    });
    const url = await store.presignDownload('report.pdf');
    expect(url).toContain(SERVICE_KEY);
    expect(stub.calls).toHaveLength(0);
  });

  it('keeps the existing client for every non-presign call', () => {
    const stub = sts([() => credentials(SIGNER_KEY, 3600)]);
    const { store } = makeStore({ presignRoleArn: ROLE, stsClient: stub });
    expect(store.getClient()).toBeInstanceOf(S3Client);
    expect(stub.calls).toHaveLength(0);
  });
});
