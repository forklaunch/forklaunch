import {
  CreateBucketCommand,
  DeleteObjectCommand,
  DeleteObjectsCommand,
  DeleteObjectsCommandInput,
  GetObjectCommand,
  HeadBucketCommand,
  PutObjectCommand,
  PutObjectCommandInput,
  S3Client
} from '@aws-sdk/client-s3';
import {
  MetricsDefinition,
  OpenTelemetryCollector,
  TelemetryOptions
} from '@forklaunch/core/http';
import { type FieldEncryptor } from '@forklaunch/core/persistence';
import {
  ObjectStore,
  type ObjectStoreFileBody,
  type PresignDownloadOptions,
  type PresignedUpload,
  type PresignUploadOptions,
  type PutFileOptions
} from '@forklaunch/core/objectstore';
import type { ComplianceContext } from '@forklaunch/core/cache';
import { Upload } from '@aws-sdk/lib-storage';
import {
  createPresignedPost,
  type PresignedPostOptions
} from '@aws-sdk/s3-presigned-post';
import { getSignedUrl } from '@aws-sdk/s3-request-presigner';
import { AssumeRoleCommand, STSClient } from '@aws-sdk/client-sts';
import { Readable } from 'stream';

// v4 is the randomized, stamped envelope native (Rust) writers produce.
const ENCRYPTED_PREFIXES = ['v1:', 'v2:', 'v3:', 'v4:'] as const;

function isEncrypted(value: string): boolean {
  return ENCRYPTED_PREFIXES.some((p) => value.startsWith(p));
}

/**
 * Options for configuring encryption on the S3 object store.
 * Required — every consumer must explicitly configure encryption.
 */
export interface S3EncryptionOptions {
  /** The FieldEncryptor instance to use for encrypting object bodies. */
  encryptor: FieldEncryptor;
}

/**
 * Options for configuring the S3ObjectStore.
 */
interface S3ObjectStoreOptions {
  /** The S3 bucket name. */
  bucket: string;
  /** Optional existing S3 client instance. */
  client?: S3Client;
  /** Optional configuration for creating a new S3 client. */
  clientConfig?: ConstructorParameters<typeof S3Client>[0];
  /**
   * Key prefix every operation is confined to (`S3_PREFIX`), for a bucket
   * shared between tenants or instances. Keys passed to the store are relative
   * to it.
   */
  prefix?: string;
  /**
   * Create the bucket on first write when it is missing. Default: only when a
   * custom endpoint is configured (local MinIO). Deployed buckets are
   * provisioned by the platform, and their task roles may not create buckets.
   */
  createBucketIfMissing?: boolean;
  /**
   * Upper bounds on presigned link lifetimes, in seconds, set by the platform
   * (`S3_PRESIGN_MAX_UPLOAD_SECONDS`, `S3_PRESIGN_MAX_DOWNLOAD_SECONDS`).
   * Defaults: 900 for uploads, 300 for downloads.
   */
  presignLimits?: { maxUploadSeconds?: number; maxDownloadSeconds?: number };
  /**
   * A role whose short-lived credentials sign presigned links
   * (`S3_PRESIGN_ROLE_ARN`, set by the platform). It may only read and write
   * objects in this bucket, so a leaked link grants nothing else, and links a
   * browser uses from outside AWS are no longer signed with the service's own
   * runtime credentials (which GuardDuty rightly treats as a theft signal).
   *
   * Unset (local development, MinIO, or an older platform): links are signed
   * with the client's own credentials, as before. If assuming the role fails,
   * the store logs a warning and falls back to the same.
   */
  presignRoleArn?: string;
  /** Session name for the signing role, shown in CloudTrail. */
  presignSessionName?: string;
  /** STS client used to assume `presignRoleArn`. Injected in tests. */
  stsClient?: STSClient;
}

/** A file body: bytes, text or a stream (streams upload in parts). */
export type S3FileBody = ObjectStoreFileBody;
export type {
  PresignDownloadOptions,
  PresignedUpload,
  PresignUploadOptions,
  PutFileOptions
};

const DEFAULT_MAX_UPLOAD_SECONDS = 900;
const DEFAULT_MAX_DOWNLOAD_SECONDS = 300;
/** IAM's ceiling for a role session reached by AssumeRole: one hour. */
const PRESIGN_SESSION_SECONDS = 3600;
/** A link must expire at least this long before the credentials that signed it. */
const PRESIGN_CREDENTIAL_MARGIN_SECONDS = 60;
/**
 * After a failed AssumeRole, links are signed with the store's own
 * credentials for this long before the role is tried again, so an
 * unreachable STS (no endpoint, no route) does not slow every link.
 */
const PRESIGN_ROLE_RETRY_SECONDS = 300;

interface PresignCredentials {
  accessKeyId: string;
  secretAccessKey: string;
  sessionToken: string;
  expiration: Date;
}

/**
 * S3 client configuration from the usual environment variables.
 *
 * Deployed on ForkLaunch, only the region is set: credentials come from the
 * service's task role through the default AWS credential chain, so no key is
 * stored in the app. Static keys are passed only when both are present (local
 * MinIO, or a bucket outside ForkLaunch). A custom endpoint implies path-style
 * addressing, which MinIO needs.
 */
export function s3ClientConfig(env: {
  url?: string;
  region?: string;
  accessKeyId?: string;
  secretAccessKey?: string;
}): NonNullable<ConstructorParameters<typeof S3Client>[0]> {
  return {
    ...(env.region ? { region: env.region } : {}),
    ...(env.url ? { endpoint: env.url, forcePathStyle: true } : {}),
    ...(env.accessKeyId && env.secretAccessKey
      ? {
          credentials: {
            accessKeyId: env.accessKeyId,
            secretAccessKey: env.secretAccessKey
          }
        }
      : {})
  };
}

/** A lifetime cap from the environment; a missing or invalid value is the default. */
function positiveSeconds(value: number | undefined, fallback: number): number {
  return value !== undefined && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : fallback;
}

/**
 * S3-backed implementation of the ObjectStore interface.
 * Provides methods for storing, retrieving, streaming, and deleting objects in S3.
 *
 * Encryption is activated per-operation when a `compliance` context is provided.
 * Without it, object bodies are stored and read as plaintext.
 */
export class S3ObjectStore implements ObjectStore<S3Client> {
  private s3: S3Client;
  private bucket: string;
  private initialized: boolean;
  private encryptor?: FieldEncryptor;
  private prefix: string;
  private createBucketIfMissing: boolean;
  private maxUploadSeconds: number;
  private maxDownloadSeconds: number;
  private presignRoleArn?: string;
  private presignSessionName: string;
  private sts?: STSClient;
  private presigner?: S3Client;
  private presignCredentials?: PresignCredentials;
  private presignRefresh?: Promise<PresignCredentials>;
  private presignRoleRetryAt = 0;

  constructor(
    private openTelemetryCollector: OpenTelemetryCollector<MetricsDefinition>,
    options: S3ObjectStoreOptions,
    private telemetryOptions: TelemetryOptions,
    encryption: S3EncryptionOptions
  ) {
    this.s3 = options.client || new S3Client(options.clientConfig || {});
    this.bucket = options.bucket;
    this.initialized = false;
    this.encryptor = encryption.encryptor;
    this.prefix = normalizePrefix(options.prefix);
    this.createBucketIfMissing =
      options.createBucketIfMissing ?? Boolean(options.clientConfig?.endpoint);
    this.maxUploadSeconds = positiveSeconds(
      options.presignLimits?.maxUploadSeconds,
      DEFAULT_MAX_UPLOAD_SECONDS
    );
    this.maxDownloadSeconds = positiveSeconds(
      options.presignLimits?.maxDownloadSeconds,
      DEFAULT_MAX_DOWNLOAD_SECONDS
    );
    this.presignSessionName = (
      options.presignSessionName || 'forklaunch-presign'
    ).slice(0, 64);
    // A custom endpoint is MinIO or another S3-compatible store: there is no
    // STS there, so a configured role is ignored rather than failing locally.
    if (options.presignRoleArn && !options.clientConfig?.endpoint) {
      this.presignRoleArn = options.presignRoleArn;
      this.sts = options.stsClient;
      const baseConfig = { ...(options.clientConfig ?? {}) };
      delete baseConfig.credentials;
      this.presigner = new S3Client({
        ...baseConfig,
        ...(baseConfig.region
          ? {}
          : options.client
            ? { region: options.client.config.region }
            : {}),
        credentials: async () => {
          if (!this.presignCredentials) {
            throw new Error('presign credentials were not resolved');
          }
          return this.presignCredentials;
        }
      });
    }
  }

  /**
   * Credentials of the signing role, valid for at least `lifetime` more
   * seconds. Refreshed (one AssumeRole in flight at a time) when the cached
   * session would expire before a link signed now.
   */
  private async signingCredentials(
    lifetime: number
  ): Promise<PresignCredentials> {
    const needed =
      Date.now() + (lifetime + PRESIGN_CREDENTIAL_MARGIN_SECONDS) * 1000;
    const cached = this.presignCredentials;
    if (cached && cached.expiration.getTime() > needed) return cached;
    if (!this.presignRefresh) {
      this.presignRefresh = this.assumePresignRole().finally(() => {
        this.presignRefresh = undefined;
      });
    }
    const fresh = await this.presignRefresh;
    if (fresh.expiration.getTime() <= needed) {
      throw new Error(
        `Presign role session ends before a ${lifetime}s link would expire`
      );
    }
    return fresh;
  }

  private async assumePresignRole(): Promise<PresignCredentials> {
    if (!this.sts) {
      const region = this.presigner?.config.region;
      this.sts = new STSClient({
        ...(region ? { region } : {}),
        maxAttempts: 2
      });
    }
    const result = await this.sts.send(
      new AssumeRoleCommand({
        RoleArn: this.presignRoleArn,
        RoleSessionName: this.presignSessionName,
        DurationSeconds: PRESIGN_SESSION_SECONDS
      })
    );
    const c = result.Credentials;
    if (
      !c?.AccessKeyId ||
      !c.SecretAccessKey ||
      !c.SessionToken ||
      !c.Expiration
    ) {
      throw new Error('AssumeRole returned no credentials');
    }
    this.presignCredentials = {
      accessKeyId: c.AccessKeyId,
      secretAccessKey: c.SecretAccessKey,
      sessionToken: c.SessionToken,
      expiration: new Date(c.Expiration)
    };
    return this.presignCredentials;
  }

  /**
   * The client that signs a link of `lifetime` seconds: the signing role's
   * when one is configured and reachable, otherwise this store's own.
   */
  private async signerFor(lifetime: number): Promise<S3Client> {
    if (!this.presigner || Date.now() < this.presignRoleRetryAt) return this.s3;
    try {
      await this.signingCredentials(lifetime);
      return this.presigner;
    } catch (error) {
      this.presignRoleRetryAt = Date.now() + PRESIGN_ROLE_RETRY_SECONDS * 1000;
      this.openTelemetryCollector.warn(
        `[S3ObjectStore] Could not assume the presign role; signing with the service credentials for the next ${PRESIGN_ROLE_RETRY_SECONDS}s`,
        {
          presignRoleArn: this.presignRoleArn,
          error: error instanceof Error ? error.message : String(error)
        }
      );
      return this.s3;
    }
  }

  /** The full object key for a key relative to this store. */
  private key(objectKey: string): string {
    let start = 0;
    while (objectKey[start] === '/') start += 1;
    return `${this.prefix}${objectKey.slice(start)}`;
  }

  private lifetime(
    requested: number | undefined,
    cap: number,
    kind: 'upload' | 'download'
  ): number {
    if (requested === undefined) return cap;
    if (!Number.isFinite(requested) || requested <= 0) {
      throw new Error(`Presigned ${kind} lifetime must be a positive number`);
    }
    if (requested > cap) {
      throw new Error(
        `Presigned ${kind} lifetime of ${requested}s exceeds the cap of ${cap}s ` +
          `(S3_PRESIGN_MAX_${kind.toUpperCase()}_SECONDS)`
      );
    }
    return Math.floor(requested);
  }

  // ---------------------------------------------------------------------------
  // Encryption helpers — only active when compliance context is provided
  // ---------------------------------------------------------------------------

  private encryptBody(body: string, compliance?: ComplianceContext): string {
    if (!compliance || !this.encryptor) return body;
    return this.encryptor.encrypt(body, compliance.tenantId) ?? body;
  }

  private decryptBody(body: string, compliance?: ComplianceContext): string {
    if (!compliance || !this.encryptor) return body;
    if (!isEncrypted(body)) return body;
    try {
      return this.encryptor.decrypt(body, compliance.tenantId) ?? body;
    } catch {
      return body;
    }
  }

  // ---------------------------------------------------------------------------
  // Internal
  // ---------------------------------------------------------------------------

  private async ensureBucketExists() {
    if (!this.createBucketIfMissing) {
      this.initialized = true;
      return;
    }
    try {
      await this.s3.send(new HeadBucketCommand({ Bucket: this.bucket }));
    } catch {
      await this.s3.send(new CreateBucketCommand({ Bucket: this.bucket }));
    }

    this.initialized = true;
  }

  async putObject<T>(
    object: T & { key: string },
    compliance?: ComplianceContext
  ): Promise<void> {
    if (!this.initialized) {
      await this.ensureBucketExists();
    }

    const { key, ...rest } = object;
    const body = this.encryptBody(JSON.stringify(rest), compliance);
    const params: PutObjectCommandInput = {
      Bucket: this.bucket,
      Key: this.key(key),
      Body: body,
      ContentType: 'application/json'
    };
    await this.s3.send(new PutObjectCommand(params));
  }

  async putBatchObjects<T>(
    objects: (T & { key: string })[],
    compliance?: ComplianceContext
  ): Promise<void> {
    await Promise.all(objects.map((obj) => this.putObject(obj, compliance)));
  }

  async streamUploadObject<T>(
    object: T & { key: string },
    compliance?: ComplianceContext
  ): Promise<void> {
    await this.putObject(object, compliance);
  }

  async streamUploadBatchObjects<T>(
    objects: (T & { key: string })[],
    compliance?: ComplianceContext
  ): Promise<void> {
    await this.putBatchObjects(objects, compliance);
  }

  async deleteObject(objectKey: string): Promise<void> {
    await this.s3.send(
      new DeleteObjectCommand({ Bucket: this.bucket, Key: this.key(objectKey) })
    );
  }

  async deleteBatchObjects(objectKeys: string[]): Promise<void> {
    const params: DeleteObjectsCommandInput = {
      Bucket: this.bucket,
      Delete: {
        Objects: objectKeys.map((Key) => ({ Key: this.key(Key) }))
      }
    };
    await this.s3.send(new DeleteObjectsCommand(params));
  }

  async readObject<T>(
    objectKey: string,
    compliance?: ComplianceContext
  ): Promise<T> {
    const resp = await this.s3.send(
      new GetObjectCommand({ Bucket: this.bucket, Key: this.key(objectKey) })
    );

    if (!resp.Body) {
      throw new Error('S3 did not return a body');
    }

    const raw = await resp.Body.transformToString();
    return JSON.parse(this.decryptBody(raw, compliance)) as T;
  }

  async readBatchObjects<T>(
    objectKeys: string[],
    compliance?: ComplianceContext
  ): Promise<T[]> {
    return Promise.all(
      objectKeys.map((key) => this.readObject<T>(key, compliance))
    );
  }

  async streamDownloadObject(objectKey: string): Promise<Readable> {
    const resp = await this.s3.send(
      new GetObjectCommand({ Bucket: this.bucket, Key: this.key(objectKey) })
    );
    const webStream = resp.Body?.transformToWebStream();
    if (!webStream) {
      throw new Error('S3 did not return a stream');
    }

    return Readable.fromWeb(
      webStream as Parameters<typeof Readable.fromWeb>[0]
    );
  }

  async streamDownloadBatchObjects(objectKeys: string[]): Promise<Readable[]> {
    return Promise.all(objectKeys.map((key) => this.streamDownloadObject(key)));
  }

  /**
   * Store a file as-is: bytes, text or a stream, with its content type.
   * Unlike `putObject`, the body is not JSON-encoded and not encrypted by the
   * app; the bucket's own KMS encryption applies. Streams upload in parts.
   */
  async putFile(
    objectKey: string,
    body: S3FileBody,
    options: PutFileOptions
  ): Promise<void> {
    if (!this.initialized) {
      await this.ensureBucketExists();
    }
    const params: PutObjectCommandInput = {
      Bucket: this.bucket,
      Key: this.key(objectKey),
      Body: body,
      ContentType: options.contentType,
      ...(options.filename
        ? { ContentDisposition: contentDisposition(options.filename) }
        : {}),
      ...(options.metadata ? { Metadata: options.metadata } : {})
    };
    if (body instanceof Readable) {
      await new Upload({ client: this.s3, params }).done();
      return;
    }
    await this.s3.send(new PutObjectCommand(params));
  }

  /**
   * A short-lived grant for a browser to upload one file straight to S3.
   * It is a presigned POST, so S3 itself enforces the size limit and the
   * content type. The bucket's CORS rules, set by the platform, decide which
   * sites may use it.
   */
  async presignUpload(
    objectKey: string,
    options: PresignUploadOptions
  ): Promise<PresignedUpload> {
    if (!Number.isInteger(options.maxBytes) || options.maxBytes <= 0) {
      throw new Error('presignUpload needs a positive integer maxBytes');
    }
    if (!this.initialized) {
      await this.ensureBucketExists();
    }
    const expires = this.lifetime(
      options.expiresIn,
      this.maxUploadSeconds,
      'upload'
    );
    const key = this.key(objectKey);
    const post: PresignedPostOptions = {
      Bucket: this.bucket,
      Key: key,
      Conditions: [
        ['content-length-range', 1, options.maxBytes],
        ['eq', '$Content-Type', options.contentType]
      ],
      Fields: { 'Content-Type': options.contentType },
      Expires: expires
    };
    const { url, fields } = await createPresignedPost(
      await this.signerFor(expires),
      post
    );
    return {
      url,
      fields,
      key: objectKey,
      expiresAt: new Date(Date.now() + expires * 1000)
    };
  }

  /** A short-lived link to download one object. */
  async presignDownload(
    objectKey: string,
    options: PresignDownloadOptions = {}
  ): Promise<string> {
    const expiresIn = this.lifetime(
      options.expiresIn,
      this.maxDownloadSeconds,
      'download'
    );
    return getSignedUrl(
      await this.signerFor(expiresIn),
      new GetObjectCommand({
        Bucket: this.bucket,
        Key: this.key(objectKey),
        ...(options.filename
          ? { ResponseContentDisposition: contentDisposition(options.filename) }
          : {})
      }),
      { expiresIn }
    );
  }

  getClient(): S3Client {
    return this.s3;
  }
}

/** `a/b` and `a/b/` both confine keys under `a/b/`; empty means no prefix. */
function normalizePrefix(prefix: string | undefined): string {
  if (!prefix) return '';
  let start = 0;
  while (prefix[start] === '/') start += 1;
  let end = prefix.length;
  while (end > start && prefix[end - 1] === '/') end -= 1;
  return end > start ? `${prefix.slice(start, end)}/` : '';
}

/** An attachment Content-Disposition with an RFC 5987 UTF-8 filename. */
function contentDisposition(filename: string): string {
  const ascii = filename.replace(/[^\x20-\x7e]|["\\]/g, '_');
  return `attachment; filename="${ascii}"; filename*=UTF-8''${encodeURIComponent(filename)}`;
}
