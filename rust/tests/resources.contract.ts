import 'reflect-metadata';
import assert = require('node:assert/strict');
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { AmqpConnection } from '@golevelup/nestjs-rabbitmq';
import { Test } from '@nestjs/testing';
import { getModelToken } from '@nestjs/sequelize';
import { Sequelize } from 'sequelize-typescript';
import models from '../../src/configs/models';
import { ActivityEventsService } from '../../src/modules/activity-events/activity-events.service';
import { ProjectAccessService } from '../../src/modules/projects/project-access.service';
import { S3Service } from '../../src/modules/s3/s3.service';
import { ProductionQueueWorkProvider } from '../../src/modules/tasks/production-queue-work.provider';
import { TasksService } from '../../src/modules/tasks/tasks.service';
import { WsGateway } from '../../src/modules/ws/ws.gateway';

const route = 'board.production-planning.resources';

function testUrl(name: string): URL {
  const url = new URL(process.env[name] || '');
  assert.match(url.pathname, /^\/board_rust_test(?:_[a-z0-9_]+)?$/, name);

  return url;
}

test(
  'production resource discovery matches Nest over RabbitMQ',
  { timeout: 35000 },
  async t => {
    const databaseUrl = testUrl('BOARD_RUST_TEST_DATABASE_URL');
    const rabbitUrl = testUrl('BOARD_RUST_TEST_RABBITMQ_URL');
    const schema = 'resources_' + randomUUID().replace(/-/g, '');
    const options = '-csearch_path=' + schema;
    const database = new Sequelize(databaseUrl.href, {
      logging: false,
      dialectOptions: { options }
    });
    t.after(() => database.close());
    await database.query('CREATE SCHEMA ' + schema);
    const broker = new AmqpConnection({
      uri: rabbitUrl.href,
      exchanges: [{ name: 'erp', type: 'topic' }]
    });
    const app = await Test.createTestingModule({
      providers: [
        TasksService,
        ProductionQueueWorkProvider,
        { provide: AmqpConnection, useValue: broker },
        { provide: Sequelize, useValue: database },
        ...models.map(model => ({
          provide: getModelToken(model),
          useValue: model
        })),
        ...[
          S3Service,
          WsGateway,
          ProjectAccessService,
          ActivityEventsService
        ].map(provide => ({ provide, useValue: {} }))
      ]
    }).compile();
    const reference = app.get(ProductionQueueWorkProvider);
    try {
      await broker.init();
      const queue = await broker.channel.assertQueue(route, { durable: true });
      assert.equal(
        queue.consumerCount,
        0,
        'Supply a separate empty RabbitMQ vhost for this test'
      );
      assert.equal(queue.messageCount, 0);
      await database.query(
        readFileSync(join(__dirname, 'resources-fixture.sql'), 'utf8')
      );
      databaseUrl.searchParams.set('options', options);
      const worker = spawn(
        process.env.BOARD_RUST_BIN ||
          join(
            __dirname,
            '..',
            'target',
            'debug',
            process.platform === 'win32'
              ? 'board-production-resources.exe'
              : 'board-production-resources'
          ),
        [],
        {
          env: {
            ...process.env,
            DATABASE_URL: databaseUrl.href,
            RABBITMQ_URL: rabbitUrl.href
          },
          stdio: 'inherit'
        }
      );
      const stopped = once(worker, 'exit');
      try {
        await Promise.race([
          (async (): Promise<void> => {
            for (let attempt = 0; attempt < 80; attempt++) {
              if ((await broker.channel.checkQueue(route)).consumerCount === 1)
                return;
              await delay(100);
            }
            throw new Error('Rust consumer did not start');
          })(),
          stopped.then(() => {
            throw new Error('Rust worker exited during startup');
          })
        ]);

        const request = (timeout = 3000): Promise<{ resourceIds: number[] }> =>
          broker.request({
            exchange: 'erp',
            routingKey: route,
            payload: {},
            timeout,
            headers: { 'X-Request-ID': randomUUID() }
          });

        const compare = async (expected: number[]): Promise<void> => {
          const nest = await reference.resources();
          assert.deepEqual(nest, { resourceIds: expected });
          assert.deepEqual(await request(), nest);
        };

        await t.test(
          'selected columns, project members, valid distinct ERP IDs in numeric order',
          () => compare([8, 45, 2147483647])
        );
        await t.test(
          'default status for empty selection and for disabled production display',
          async () => {
            await database.query(
              "UPDATE projects SET production_in_progress_column_ids = '{}'"
            );
            await compare([13]);
            await database.query(
              "UPDATE projects SET production_in_progress_column_ids = '{11}', show_in_production = false"
            );
            await compare([13]);
          }
        );
        await t.test(
          'archiving a task, column, board or project removes its assignments',
          async () => {
            for (const table of [
              'tasks',
              'board_columns',
              'boards',
              'projects'
            ]) {
              await database.query(
                'UPDATE ' + table + ' SET "deletedAt" = now()'
              );
              await compare([]);
              await database.query(
                'UPDATE ' + table + ' SET "deletedAt" = NULL'
              );
            }
          }
        );
        await t.test(
          'service messages and invalid JSON leave the next RPC available',
          async () => {
            await broker.publish(
              'erp',
              'board.production-planning.changed',
              {}
            );
            await broker.publish('erp', route, Buffer.from('{'));
            await compare([13]);
          }
        );
        await t.test(
          'an in-flight request succeeds after a brief database interruption',
          async () => {
            await database.query(
              'ALTER TABLE tasks RENAME TO tasks_unavailable'
            );
            const pending = request();
            await delay(100);
            await database.query(
              'ALTER TABLE tasks_unavailable RENAME TO tasks'
            );
            assert.deepEqual(await pending, { resourceIds: [13] });
          }
        );
        await t.test(
          'a database failure cannot look like an empty production plan',
          async () => {
            await database.query(
              'ALTER TABLE tasks RENAME TO tasks_unavailable'
            );
            await assert.rejects(request(600), /timeout/i);
            await database.query(
              'ALTER TABLE tasks_unavailable RENAME TO tasks'
            );
            await compare([13]);
          }
        );
      } finally {
        worker.kill();
        await stopped;
      }
    } finally {
      await broker.close();
      await app.close();
      await database.query('DROP SCHEMA ' + schema + ' CASCADE');
    }
  }
);
