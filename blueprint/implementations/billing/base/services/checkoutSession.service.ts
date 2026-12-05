import { IdDto } from '@forklaunch/common';
import { createCacheKey, TtlCache } from '@forklaunch/core/cache';
import {
  evaluateTelemetryOptions,
  MetricsDefinition,
  OpenTelemetryCollector,
  TelemetryOptions
} from '@forklaunch/core/http';
import { CheckoutSessionService } from '@forklaunch/interfaces-billing/interfaces';
import { CreateCheckoutSessionDto } from '@forklaunch/interfaces-billing/types';
import { AnySchemaValidator } from '@forklaunch/validator';
import { EntityManager } from '@mikro-orm/core';
import { CheckoutSession } from '../persistence/entities';
import { BaseCheckoutSessionDtos } from '../domain/types/baseBillingDto.types';
import { BaseCheckoutSessionEntities } from '../domain/types/baseBillingEntity.types';
import { CheckoutSessionMappers } from '../domain/types/checkoutSession.mapper.types';
import { cachedSessionDto } from '../utils/cachedSessionDto';

export class BaseCheckoutSessionService<
  SchemaValidator extends AnySchemaValidator,
  PaymentMethodEnum,
  CurrencyEnum,
  StatusEnum,
  MapperEntities extends BaseCheckoutSessionEntities,
  MapperDomains extends BaseCheckoutSessionDtos<
    PaymentMethodEnum,
    CurrencyEnum,
    StatusEnum
  > = BaseCheckoutSessionDtos<PaymentMethodEnum, CurrencyEnum, StatusEnum>
> implements CheckoutSessionService<
  PaymentMethodEnum,
  CurrencyEnum,
  StatusEnum
> {
  private evaluatedTelemetryOptions: {
    logging?: boolean;
    metrics?: boolean;
    tracing?: boolean;
  };
  protected enableDatabaseBackup: boolean;
  public em: EntityManager;
  protected cache: TtlCache;
  protected openTelemetryCollector: OpenTelemetryCollector<MetricsDefinition>;
  protected schemaValidator: SchemaValidator;
  protected mappers: CheckoutSessionMappers<
    PaymentMethodEnum,
    CurrencyEnum,
    StatusEnum,
    MapperEntities,
    MapperDomains
  >;

  constructor(
    em: EntityManager,
    cache: TtlCache,
    openTelemetryCollector: OpenTelemetryCollector<MetricsDefinition>,
    schemaValidator: SchemaValidator,
    mappers: CheckoutSessionMappers<
      PaymentMethodEnum,
      CurrencyEnum,
      StatusEnum,
      MapperEntities,
      MapperDomains
    >,
    options?: {
      telemetry?: TelemetryOptions;
      enableDatabaseBackup?: boolean;
    }
  ) {
    this.em = em;
    this.cache = cache;
    this.openTelemetryCollector = openTelemetryCollector;
    this.schemaValidator = schemaValidator;
    this.mappers = mappers;
    this.enableDatabaseBackup = options?.enableDatabaseBackup ?? false;
    this.evaluatedTelemetryOptions = options?.telemetry
      ? evaluateTelemetryOptions(options.telemetry).enabled
      : {
          logging: false,
          metrics: false,
          tracing: false
        };
  }

  protected createCacheKey = createCacheKey('checkout_session');

  async createCheckoutSession(
    checkoutSessionDto: CreateCheckoutSessionDto<
      PaymentMethodEnum,
      CurrencyEnum,
      StatusEnum
    >,
    ...args: unknown[]
  ): Promise<MapperDomains['CheckoutSessionMapper']> {
    if (this.evaluatedTelemetryOptions.logging) {
      this.openTelemetryCollector.info(
        'Creating checkout session',
        checkoutSessionDto
      );
    }

    const checkoutSession =
      await this.mappers.CreateCheckoutSessionMapper.toEntity(
        checkoutSessionDto,
        args[0] instanceof EntityManager ? args[0] : this.em,
        ...(args[0] instanceof EntityManager ? args.slice(1) : args)
      );

    const createdCheckoutSessionDto =
      await this.mappers.CheckoutSessionMapper.toDto(checkoutSession);

    if (this.enableDatabaseBackup) {
      await this.em.persist(checkoutSession).flush();
    }

    await this.cache.putRecord({
      key: this.createCacheKey(createdCheckoutSessionDto.id),
      value: createdCheckoutSessionDto,
      ttlMilliseconds: this.cache.getTtlMilliseconds()
    });

    return createdCheckoutSessionDto;
  }

  async getCheckoutSession({
    id
  }: IdDto): Promise<MapperDomains['CheckoutSessionMapper']> {
    const checkoutSession = await this.readCheckoutSession(id);
    if (!checkoutSession) {
      throw new Error('Session not found');
    }

    // Creation already mapped this DTO. A cache-only session has no database
    // entity for the update mapper to load, and a read must not mutate one.
    return cachedSessionDto(checkoutSession, id);
  }

  async expireCheckoutSession({ id }: IdDto): Promise<void> {
    if (!(await this.readCheckoutSession(id))) {
      throw new Error('Session not found');
    }
    await this.cache.deleteRecord(this.createCacheKey(id));
  }

  /**
   * The cached session, or, once the cache entry has expired (an hour by
   * default, while Stripe keeps a session open for 24), the stored row when
   * the database backup is on, cached again. `undefined` when neither has it.
   */
  protected async readCheckoutSession(
    id: string
  ): Promise<MapperDomains['CheckoutSessionMapper'] | undefined> {
    const cacheKey = this.createCacheKey(id);
    try {
      const cached =
        await this.cache.readRecord<MapperDomains['CheckoutSessionMapper']>(
          cacheKey
        );
      if (cached?.value) return cached.value;
    } catch {
      // a miss: RedisTtlCache throws rather than returning nothing
    }
    if (!this.enableDatabaseBackup) return undefined;
    const row = await this.em.findOne(
      this.mappers.CheckoutSessionMapper.entity as typeof CheckoutSession,
      { id }
    );
    if (!row) return undefined;
    const dto = await this.mappers.CheckoutSessionMapper.toDto(
      row as Parameters<typeof this.mappers.CheckoutSessionMapper.toDto>[0]
    );
    await this.cache.putRecord({
      key: cacheKey,
      value: dto,
      ttlMilliseconds: this.cache.getTtlMilliseconds()
    });
    return dto;
  }

  async handleCheckoutSuccess({ id }: IdDto): Promise<void> {
    if (this.evaluatedTelemetryOptions.logging) {
      this.openTelemetryCollector.info('Checkout success', { id });
    }

    if (this.enableDatabaseBackup) {
      const checkoutSession = await this.em.upsert(
        this.mappers.CheckoutSessionMapper.entity as typeof CheckoutSession,
        {
          id,
          status: 'SUCCESS'
        }
      );
      await this.em.persist(checkoutSession).flush();
    }

    await this.cache.deleteRecord(this.createCacheKey(id));
  }

  async handleCheckoutFailure({ id }: IdDto): Promise<void> {
    if (this.evaluatedTelemetryOptions.logging) {
      this.openTelemetryCollector.info('Checkout failure', { id });
    }

    if (this.enableDatabaseBackup) {
      const checkoutSession = await this.em.upsert(
        this.mappers.CheckoutSessionMapper.entity as typeof CheckoutSession,
        {
          id,
          status: 'FAILED'
        }
      );
      await this.em.persist(checkoutSession).flush();
    }

    await this.cache.deleteRecord(this.createCacheKey(id));
  }
}
