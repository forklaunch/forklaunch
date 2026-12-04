import { OpenTelemetryCollector } from '@forklaunch/core/http';{{#is_worker}}
import { WorkerProducer } from '@forklaunch/interfaces-worker/interfaces';
import type { {{pascal_case_name}}EventRecord } from '../types/{{camel_case_name}}EventRecord.types';
import { v4 } from 'uuid';{{/is_worker}}{{^is_worker}}{{#is_database_enabled}}
import { EntityManager } from '@mikro-orm/core';{{/is_database_enabled}}{{/is_worker}}{{^with_mappers}}{{^is_worker}}
{{/is_worker}}
import { Schema } from '@forklaunch/validator';{{/with_mappers}}
import { SchemaValidator } from '@{{app_name}}/core';
import { Metrics } from '@{{app_name}}/monitoring';
import { {{pascal_case_name}}Service } from '../interfaces/{{camel_case_name}}.interface';{{#with_mappers}}
import {
  {{pascal_case_name}}RequestDto,
  {{pascal_case_name}}ResponseDto
} from '../types/{{camel_case_name}}.types';
import {
  {{pascal_case_name}}RequestMapper,
  {{pascal_case_name}}ResponseMapper
} from '../mappers/{{camel_case_name}}.mappers';{{/with_mappers}}{{^with_mappers}}
import {
  {{pascal_case_name}}RequestSchema,
  {{pascal_case_name}}ResponseSchema
} from '../schemas/{{camel_case_name}}.schema';{{^is_worker}}{{#is_database_enabled}}
import { {{pascal_case_name}}Record } from '../../persistence/entities';{{/is_database_enabled}}{{/is_worker}}

// When not using mappers, work directly with schema-validated types
type {{pascal_case_name}}Request = Schema<typeof {{pascal_case_name}}RequestSchema, SchemaValidator>;
type {{pascal_case_name}}Response = Schema<typeof {{pascal_case_name}}ResponseSchema, SchemaValidator>;{{/with_mappers}}

// Base{{pascal_case_name}}Service class that implements the {{pascal_case_name}}Service interface
export class Base{{pascal_case_name}}Service implements {{pascal_case_name}}Service { {{^is_worker}}{{#is_database_enabled}}
  private entityManager: EntityManager;{{/is_database_enabled}}{{/is_worker}}{{#is_worker}}
  private workerProducer: WorkerProducer<{{pascal_case_name}}EventRecord>;{{/is_worker}}
  private readonly openTelemetryCollector: OpenTelemetryCollector<Metrics>;

  constructor({{^is_worker}}{{#is_database_enabled}}
    entityManager: EntityManager,{{/is_database_enabled}}{{/is_worker}}{{#is_worker}}
    workerProducer: WorkerProducer<{{pascal_case_name}}EventRecord>,{{/is_worker}}
    openTelemetryCollector: OpenTelemetryCollector<Metrics>
  ) { {{^is_worker}}{{#is_database_enabled}}
    this.entityManager = entityManager;{{/is_database_enabled}}{{/is_worker}}{{#is_worker}}
    this.workerProducer = workerProducer;{{/is_worker}}
    this.openTelemetryCollector = openTelemetryCollector;
  }

  // {{camel_case_name}}Post method that implements the {{pascal_case_name}}Service interface
  {{camel_case_name}}Post = async ({{#with_mappers}}
    dto: {{pascal_case_name}}RequestDto
  ): Promise<{{pascal_case_name}}ResponseDto> => {
    const entity = await {{pascal_case_name}}RequestMapper.toEntity(
      dto{{^is_worker}},
      this.entityManager{{/is_worker}}
    );
    {{#is_worker}}
    await this.workerProducer.enqueueJob(entity);{{/is_worker}}{{^is_worker}}
    await this.entityManager.persist(entity).flush();
    {{/is_worker}}
    return {{pascal_case_name}}ResponseMapper.toDto(entity);{{/with_mappers}}{{^with_mappers}}
    data: {{pascal_case_name}}Request
  ): Promise<{{pascal_case_name}}Response> => {
    // Map from request data to entity (inline DTO → Entity conversion)
    {{^is_worker}}{{#is_database_enabled}}const entity = this.entityManager.create({{pascal_case_name}}Record, {
      ...data
    });
    await this.entityManager.persist(entity).flush();{{/is_database_enabled}}{{^is_database_enabled}}// This service stores nothing (it was created with `--database none`).
    const entity: {{pascal_case_name}}Response = { ...data };{{/is_database_enabled}}{{/is_worker}}{{#is_worker}}const entity: {{pascal_case_name}}EventRecord = {
      id: v4(),
      ...data,
      processed: false,
      retryCount: 0,
      createdAt: new Date(),
      updatedAt: new Date()
    };
    await this.workerProducer.enqueueJob(entity);{{/is_worker}}

    // Map from entity to response (inline Entity → DTO conversion)
    {{^is_worker}}return entity;{{/is_worker}}{{#is_worker}}const { id: _id, createdAt: _createdAt, updatedAt: _updatedAt, ...response } = entity;
    return response as {{pascal_case_name}}Response;{{/is_worker}}{{/with_mappers}}
  };
}
