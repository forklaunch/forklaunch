import { createServer } from 'node:net';
import { GenericContainer, StartedTestContainer, Wait } from 'testcontainers';

/**
 * How long a container may take to start and report ready. Creating a
 * container on a busy Docker daemon can take tens of seconds on its own.
 */
const STARTUP_TIMEOUT_MS = 240_000;

/** A TCP port that is free on the host right now. */
async function freeHostPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.unref();
    server.once('error', reject);
    server.listen(0, () => {
      const address = server.address();
      const port = typeof address === 'object' && address ? address.port : 0;
      server.close(() => resolve(port));
    });
  });
}

export type DatabaseType =
  | 'postgres'
  | 'postgresql'
  | 'mysql'
  | 'mariadb'
  | 'mongodb'
  | 'mongo'
  | 'mssql'
  | 'libsql'
  | 'sqlite';

export interface PostgresConfig {
  user?: string;
  password?: string;
  database?: string;
  command?: string[];
}

export interface MySQLConfig {
  user?: string;
  password?: string;
  database?: string;
  rootPassword?: string;
}

export interface MongoDBConfig {
  user?: string;
  password?: string;
  database?: string;
}

export interface MSSQLConfig {
  user?: string;
  password?: string;
  database?: string;
  saPassword?: string;
}

export interface SQLiteConfig {
  database?: string;
}

export interface RedisConfig {
  command?: string[];
}

export interface KafkaConfig {
  /** Kafka cluster ID: a base64-encoded UUID, as KRaft requires */
  clusterId?: string;
  /** Number of partitions */
  numPartitions?: number;
  /** Replication factor */
  replicationFactor?: number;
  /** Additional environment variables */
  env?: Record<string, string>;
}

export interface S3Config {
  /** MinIO root user (access key) */
  rootUser?: string;
  /** MinIO root password (secret key) */
  rootPassword?: string;
  /** Default bucket to create */
  defaultBucket?: string;
  /** Region */
  region?: string;
}

export type DatabaseConfig =
  PostgresConfig | MySQLConfig | MongoDBConfig | MSSQLConfig | SQLiteConfig;

/**
 * Manages test containers (PostgreSQL, MySQL, MongoDB, Redis, etc.) for E2E testing
 */
/**
 * MinIO no longer publishes community images (`minio/minio` cannot be
 * pulled). This is the image generated docker-compose files use, pinned to
 * the same digest; keep it in step with `MINIO_IMAGE` in
 * `cli/src/core/docker.rs`. It ships both `minio` and `mc`.
 */
export const MINIO_IMAGE =
  'cgr.dev/chainguard/minio@sha256:32c504bea4574d8f29d719b37bc0dad920ecf3e22b81dc5cea0bb105af2ce10f';

export class TestContainerManager {
  private containers: StartedTestContainer[] = [];

  /**
   * Setup database container based on type
   */
  async setupDatabaseContainer(
    type: DatabaseType,
    config: DatabaseConfig = {}
  ): Promise<StartedTestContainer | null> {
    const normalizedType = this.normalizeDatabaseType(type);

    switch (normalizedType) {
      case 'postgres':
        return this.setupPostgresContainer(config as PostgresConfig);
      case 'mysql':
        return this.setupMySQLContainer(config as MySQLConfig);
      case 'mongodb':
        return this.setupMongoDBContainer(config as MongoDBConfig);
      case 'mssql':
        return this.setupMSSQLContainer(config as MSSQLConfig);
      case 'sqlite':
        // SQLite doesn't need a container (file-based)
        return null;
      default:
        throw new Error(`Unsupported database type: ${type}`);
    }
  }

  /**
   * Normalize database type aliases
   */
  private normalizeDatabaseType(
    type: DatabaseType
  ): 'postgres' | 'mysql' | 'mongodb' | 'mssql' | 'sqlite' {
    switch (type) {
      case 'postgres':
      case 'postgresql':
        return 'postgres';
      case 'mysql':
      case 'mariadb':
        return 'mysql';
      case 'mongodb':
      case 'mongo':
        return 'mongodb';
      case 'mssql':
        return 'mssql';
      case 'sqlite':
      case 'libsql':
        return 'sqlite';
      default:
        throw new Error(`Unknown database type: ${type}`);
    }
  }

  /**
   * Setup PostgreSQL test container
   */
  async setupPostgresContainer(
    config: PostgresConfig = {}
  ): Promise<StartedTestContainer> {
    const {
      user = 'test_user',
      password = 'test_password',
      database = 'test_db',
      command = ['postgres', '-c', 'log_statement=all']
    } = config;

    const container = await new GenericContainer('postgres:latest')
      .withExposedPorts(5432)
      .withEnvironment({
        POSTGRES_USER: user,
        POSTGRES_PASSWORD: password,
        POSTGRES_DB: database
      })
      .withCommand(command)
      // The image's entrypoint runs a temporary server for initdb, stops it
      // and starts the real one; the port is briefly open in between. The
      // second "ready" line is the real server. (A log wait also avoids the
      // default port check's `docker exec`, which hangs under Bun.)
      .withWaitStrategy(
        Wait.forLogMessage(/database system is ready to accept connections/, 2)
      )
      .withStartupTimeout(STARTUP_TIMEOUT_MS)
      .start();

    this.containers.push(container);
    return container;
  }

  /**
   * Setup MySQL test container
   */
  async setupMySQLContainer(
    config: MySQLConfig = {}
  ): Promise<StartedTestContainer> {
    const {
      user = 'test_user',
      password = 'test_password',
      database = 'test_db',
      rootPassword = 'root_password'
    } = config;

    const container = await new GenericContainer('mysql:8')
      .withExposedPorts(3306)
      .withEnvironment({
        MYSQL_ROOT_PASSWORD: rootPassword,
        MYSQL_DATABASE: database,
        MYSQL_USER: user,
        MYSQL_PASSWORD: password
      })
      .start();

    this.containers.push(container);
    return container;
  }

  /**
   * Setup MongoDB test container
   */
  async setupMongoDBContainer(
    config: MongoDBConfig = {}
  ): Promise<StartedTestContainer> {
    const {
      user = 'test_user',
      password = 'test_password',
      database = 'test_db'
    } = config;

    const container = await new GenericContainer('mongo:latest')
      .withExposedPorts(27017)
      .withEnvironment({
        MONGO_INITDB_ROOT_USERNAME: user,
        MONGO_INITDB_ROOT_PASSWORD: password,
        MONGO_INITDB_DATABASE: database
      })
      .start();

    this.containers.push(container);
    return container;
  }

  /**
   * Setup Microsoft SQL Server test container
   */
  async setupMSSQLContainer(
    config: MSSQLConfig = {}
  ): Promise<StartedTestContainer> {
    const {
      // eslint-disable-next-line @typescript-eslint/no-unused-vars
      user = 'SA',
      // eslint-disable-next-line @typescript-eslint/no-unused-vars
      password = 'Test_Password123!',
      // eslint-disable-next-line @typescript-eslint/no-unused-vars
      database = 'test_db',
      saPassword = 'Test_Password123!'
    } = config;

    const container = await new GenericContainer(
      'mcr.microsoft.com/mssql/server:2022-latest'
    )
      .withExposedPorts(1433)
      .withEnvironment({
        ACCEPT_EULA: 'Y',
        SA_PASSWORD: saPassword,
        MSSQL_PID: 'Developer'
      })
      .start();

    // Wait a bit for SQL Server to be ready
    await new Promise((resolve) => setTimeout(resolve, 3000));

    this.containers.push(container);
    return container;
  }

  /**
   * Setup Redis test container
   */
  async setupRedisContainer(
    config: RedisConfig = {}
  ): Promise<StartedTestContainer> {
    const { command = ['redis-server', '--appendonly', 'yes'] } = config;

    const container = await new GenericContainer('redis:latest')
      .withExposedPorts(6379)
      .withCommand(command)
      // A log wait, not the default port wait: testcontainers checks the
      // internal port with `docker exec`, whose stream never settles under the
      // Bun runtime, so the hook hung until it timed out.
      .withWaitStrategy(Wait.forLogMessage(/Ready to accept connections/))
      .withStartupTimeout(STARTUP_TIMEOUT_MS)
      .start();

    this.containers.push(container);
    return container;
  }

  /**
   * Setup Kafka test container
   */
  async setupKafkaContainer(
    config: KafkaConfig = {}
  ): Promise<StartedTestContainer> {
    const {
      clusterId = 'MkU3OEVBNTcwNTJENDM2Qk',
      numPartitions = 1,
      replicationFactor = 1,
      env = {}
    } = config;

    // Kafka hands clients the advertised listener address, so the host
    // listener must be advertised on the port the host actually reaches: bind
    // it to a free host port chosen up front rather than a random mapping.
    // Containers stay unnamed, so concurrent test files never collide (a
    // fixed name makes Docker answer 409 Conflict).
    const hostPort = await freeHostPort();
    const container = await new GenericContainer('confluentinc/cp-kafka:latest')
      .withExposedPorts({ container: 9092, host: hostPort }, 9093)
      .withEnvironment({
        KAFKA_BROKER_ID: '1',
        KAFKA_LISTENER_SECURITY_PROTOCOL_MAP:
          'PLAINTEXT:PLAINTEXT,PLAINTEXT_HOST:PLAINTEXT,CONTROLLER:PLAINTEXT',
        KAFKA_ADVERTISED_LISTENERS: `PLAINTEXT://localhost:29092,PLAINTEXT_HOST://localhost:${hostPort}`,
        KAFKA_OFFSETS_TOPIC_REPLICATION_FACTOR: replicationFactor.toString(),
        KAFKA_TRANSACTION_STATE_LOG_MIN_ISR: '1',
        KAFKA_TRANSACTION_STATE_LOG_REPLICATION_FACTOR: '1',
        KAFKA_GROUP_INITIAL_REBALANCE_DELAY_MS: '0',
        KAFKA_NUM_PARTITIONS: numPartitions.toString(),
        KAFKA_CLUSTER_ID: clusterId,
        CLUSTER_ID: clusterId,
        KAFKA_PROCESS_ROLES: 'broker,controller',
        KAFKA_NODE_ID: '1',
        KAFKA_CONTROLLER_QUORUM_VOTERS: '1@localhost:9093',
        KAFKA_LISTENERS:
          'PLAINTEXT://0.0.0.0:29092,CONTROLLER://0.0.0.0:9093,PLAINTEXT_HOST://0.0.0.0:9092',
        KAFKA_INTER_BROKER_LISTENER_NAME: 'PLAINTEXT',
        KAFKA_CONTROLLER_LISTENER_NAMES: 'CONTROLLER',
        KAFKA_LOG_DIRS: '/tmp/kraft-combined-logs',
        ...env
      })
      .withWaitStrategy(Wait.forLogMessage(/Kafka Server started/))
      .withStartupTimeout(STARTUP_TIMEOUT_MS)
      .start();

    this.containers.push(container);
    return container;
  }

  /**
   * Setup MinIO (S3-compatible) test container
   */
  async setupS3Container(config: S3Config = {}): Promise<StartedTestContainer> {
    const {
      rootUser = 'minioadmin',
      rootPassword = 'minioadmin',
      defaultBucket = 'test-bucket',
      region = 'us-east-1'
    } = config;

    const container = await new GenericContainer(MINIO_IMAGE)
      .withExposedPorts(9000, 9001)
      .withEnvironment({
        MINIO_ROOT_USER: rootUser,
        MINIO_ROOT_PASSWORD: rootPassword,
        MINIO_REGION: region
      })
      .withCommand(['server', '/data', '--console-address', ':9001'])
      .withWaitStrategy(Wait.forHttp('/minio/health/ready', 9000))
      .withStartupTimeout(STARTUP_TIMEOUT_MS)
      .start();

    // Create default bucket if specified
    if (defaultBucket) {
      try {
        // Using MinIO client command via exec
        await container.exec([
          'mc',
          'alias',
          'set',
          'local',
          'http://localhost:9000',
          rootUser,
          rootPassword
        ]);
        const made = await container.exec([
          'mc',
          'mb',
          '--ignore-existing',
          `local/${defaultBucket}`
        ]);
        if (made.exitCode !== 0) {
          throw new Error(made.output);
        }
      } catch (error) {
        // Bucket creation might fail, but container is still usable
        console.warn('Could not create default bucket:', error);
      }
    }

    this.containers.push(container);
    return container;
  }

  /**
   * Cleanup all containers
   */
  async cleanup(): Promise<void> {
    await Promise.all(
      this.containers.map((container) =>
        container.stop({ remove: true, removeVolumes: true }).catch(() => {
          // Ignore cleanup errors
        })
      )
    );
    this.containers = [];
  }
}
