import {
  INestApplication,
  UnauthorizedException,
  ValidationPipe
} from '@nestjs/common';
import { APP_GUARD } from '@nestjs/core';
import { JwtService } from '@nestjs/jwt';
import { getModelToken } from '@nestjs/sequelize';
import { Test } from '@nestjs/testing';
import { Attributes, Model } from 'sequelize';
import { Sequelize } from 'sequelize-typescript';
import request = require('supertest');
import type { Request } from 'express';
import models from '../../../configs/models';
import { TasksController } from '../tasks.controller';
import { TimeReportPermissionGuard } from '../time-report-permission.guard';
import { ExecutorPlanningPermissionGuard } from '../executor-planning-permission.guard';
import { TasksService } from '../tasks.service';
import { TaskCommentCountersService } from '../../task-comment-counters/task-comment-counters.service';
import { Task } from '../model/task.model';
import { TaskAssignee } from '../model/task-assignee.model';
import { ProjectMember } from '../../projects/model/project-member.model';
import { CreateTaskDto } from '../dto/create-task.dto';
import { UpdateTaskDto } from '../dto/update-task.dto';
import { Board } from '../../boards/model/board.model';
import { BoardColumn } from '../../columns/model/board-column.model';
import { ColumnMovePermission } from '../../columns/interfaces/column-move-permission.interface';
import { ColumnStatus } from '../../columns/interfaces/column-status.interface';
import { Project } from '../../projects/model/project.model';
import { TaskAttributeType } from '../../projects/interfaces/task-attribute.interface';
import { ProjectAccessService } from '../../projects/project-access.service';
import { User } from '../../users/model/users.model';
import { ActivityEventsService } from '../../activity-events/activity-events.service';
import { ActivityEvent } from '../../activity-events/model/activity-event.model';
import { TokenAuth } from '../../auth/jwt-auth.guard';
import { AccessTokenService } from '../../auth/access-token.service';
import type { IUserDataToken } from '../../auth/interfaces/interface';
import { TaskEntityType } from '../interfaces/task-entity.interface';
import { S3Service } from '../../s3/s3.service';
import { WsGateway } from '../../ws/ws.gateway';

const databaseUrl = process.env.BOARD_ARCHIVE_TEST_DATABASE_URL;
const describeWithDatabase = databaseUrl ? describe : describe.skip;
const errorMessage =
  'Требуемое время готовности не может быть раньше даты начала работ';

/** Создаёт данные только в выделенной тестовой базе. */
async function persist<T extends Model>(
  record: T,
  values: Partial<Attributes<T>>
): Promise<T> {
  record.set(values);

  return record.save();
}

describeWithDatabase(
  'Task date order through HTTP with isolated PostgreSQL',
  () => {
    let sequelize: Sequelize;
    let app: INestApplication;
    let owner: User;
    let outsider: User;
    let secondExecutor: User;
    let project: Project;
    let column: BoardColumn;
    let task: Task;
    let sequence = 0;
    const ws = {
      emitTaskCreated: jest.fn(),
      emitTaskUpdated: jest.fn(),
      emitTaskMoved: jest.fn(),
      emitTaskRelocated: jest.fn(),
      emitTaskActivityChanged: jest.fn()
    };

    beforeAll(async (): Promise<void> => {
      const url = new URL(databaseUrl!);
      if (!/^\/board_archive_test_[a-z0-9_]+$/.test(url.pathname)) {
        throw new Error(
          'Date order tests require a dedicated board_archive_test_* database'
        );
      }

      sequelize = new Sequelize(databaseUrl!, {
        dialect: 'postgres',
        models,
        logging: false,
        pool: { max: 2, min: 0 }
      });
      await sequelize.sync();
      owner = await persist(User.build(), {
        initial: 'Date Owner',
        login: 'Date Owner',
        serviceNumber: 'date-owner'
      });
      outsider = await persist(User.build(), {
        initial: 'Date Outsider',
        login: 'Date Outsider',
        serviceNumber: 'date-outsider'
      });
      secondExecutor = await persist(User.build(), {
        initial: 'Date second executor',
        login: 'Date second executor',
        serviceNumber: 'date-second-executor'
      });
      const module = await Test.createTestingModule({
        controllers: [TasksController],
        providers: [
          TasksService,
          {
            provide: TaskCommentCountersService,
            useValue: { attachToTasks: jest.fn() }
          },
          ProjectAccessService,
          ActivityEventsService,
          ...models.map(model => ({
            provide: getModelToken(model),
            useValue: model
          })),
          { provide: Sequelize, useValue: sequelize },
          { provide: WsGateway, useValue: ws },
          { provide: S3Service, useValue: {} },
          { provide: JwtService, useValue: new JwtService() },
          { provide: APP_GUARD, useClass: TokenAuth },
          {
            provide: AccessTokenService,
            // Внешний обмен токена подменён; guard и права проекта настоящие.
            useValue: {
              isEnabled: (): boolean => true,
              authenticateRequest: async (
                req: Request
              ): Promise<{ token: string; user: User }> => {
                const token =
                  req.headers.authorization?.replace(/^Bearer /, '') ?? '';
                if (token === 'date-owner-token') return { token, user: owner };
                if (token === 'date-outsider-token')
                  return { token, user: outsider };
                if (token === 'date-second-executor-token')
                  return { token, user: secondExecutor };

                throw new UnauthorizedException();
              },
              toUserPayload: (user: User): IUserDataToken => ({
                id: user.id,
                login: user.login,
                serviceNumber: user.serviceNumber
              })
            }
          }
        ]
      })
        .overrideGuard(ExecutorPlanningPermissionGuard)
        .useValue({ canActivate: (): boolean => true })
        .overrideGuard(TimeReportPermissionGuard)
        .useValue({ canActivate: (): boolean => true })
        .compile();
      app = module.createNestApplication();
      app.useGlobalPipes(
        new ValidationPipe({ transform: true, whitelist: true })
      );
      await app.init();
    });

    beforeEach(async (): Promise<void> => {
      sequence += 1;
      project = await persist(Project.build(), {
        title: 'Date order QA',
        prefix: `DTA${String.fromCharCode(65 + Math.floor(sequence / 26), 65 + (sequence % 26))}`,
        createdById: owner.id,
        taskCounter: 1
      });
      const board = await persist(Board.build(), {
        title: 'Date order board',
        projectId: project.id
      });
      column = await persist(BoardColumn.build(), {
        title: 'Date order column',
        boardId: board.id
      });
      task = await persist(Task.build(), {
        title: 'Existing task',
        taskNumber: 1,
        columnId: column.id,
        createdById: owner.id,
        startDate: new Date('2026-10-10T00:00:00Z'),
        dueDate: new Date('2026-10-20T00:00:00Z')
      });
      jest.clearAllMocks();
    });

    afterAll(async (): Promise<void> => {
      await app?.close();
      await sequelize?.close();
    });

    /** Проверяет общий HTTP-контракт создания и частичного обновления. */
    function write(
      method: 'post' | 'put',
      path: string,
      payload: UpdateTaskDto,
      token = 'date-owner-token'
    ): request.Test {
      return request(app.getHttpServer())
        [method](path)
        .auth(token, { type: 'bearer' })
        .send(payload);
    }

    /** Назначения меняют только тестовые данные выделенной базы. */
    async function assignExecutor(user: User): Promise<void> {
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: user.id
      });
      await persist(TaskAssignee.build(), { taskId: task.id, userId: user.id });
    }

    it('patches attributes atomically, preserves unrelated values and validates permissions', async (): Promise<void> => {
      await project.update({
        taskAttributeDefinitions: [
          { id: 'text', name: 'Описание', type: TaskAttributeType.Text },
          { id: 'flag', name: 'Проверено', type: TaskAttributeType.Boolean },
          { id: 'count', name: 'Количество', type: TaskAttributeType.Number }
        ]
      });
      await task.update({
        customAttributeValues: { text: 'Сохранить', flag: true, count: 5 }
      });
      await Promise.all([
        write('put', `/tasks/${task.id}`, {
          customAttributeChanges: { flag: false }
        }).expect(200),
        write('put', `/tasks/${task.id}`, {
          customAttributeChanges: { count: 0 }
        }).expect(200)
      ]);
      expect((await task.reload()).customAttributeValues).toEqual({
        text: 'Сохранить',
        flag: false,
        count: 0
      });
      await write('put', `/tasks/${task.id}`, {
        customAttributeChanges: { text: null }
      }).expect(200);
      expect((await task.reload()).customAttributeValues).toEqual({
        text: null,
        flag: false,
        count: 0
      });
      await write('put', `/tasks/${task.id}`, {
        customAttributeChanges: { missing: 'x' }
      }).expect(400);
      await write('put', `/tasks/${task.id}`, {
        customAttributeChanges: { count: 'x' }
      }).expect(400);
      await write('put', `/tasks/${task.id}`, {
        customAttributeChanges: { flag: true },
        customAttributeValues: {}
      }).expect(400);
      await assignExecutor(secondExecutor);
      await project.update({
        taskPermissions: { assignee: { canEditAttributes: false } }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeChanges: { flag: true } },
        'date-second-executor-token'
      ).expect(403);
      await project.update({ attributesOwnerOnly: false });
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeChanges: { flag: true } },
        'date-second-executor-token'
      ).expect(403);
      await project.update({
        taskPermissions: { assignee: { canEditAttributes: true } }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeChanges: { flag: true } },
        'date-second-executor-token'
      ).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeChanges: { flag: false }, title: 'Нет прав' },
        'date-second-executor-token'
      ).expect(403);
      expect((await task.reload()).customAttributeValues).toEqual({
        text: null,
        flag: true,
        count: 0
      });
    });

    it('restores an empty controller list to the project owner while preserving the task author', async (): Promise<void> => {
      const recovered = await persist(Task.build(), {
        title: 'Recovered controllers',
        taskNumber: 50,
        columnId: column.id,
        createdById: outsider.id,
        controllerIds: []
      });
      expect(recovered.controllerIds).toEqual([owner.id]);
      expect(recovered.createdById).toBe(outsider.id);
      recovered.controllerIds = [];
      await recovered.save();
      expect((await recovered.reload()).controllerIds).toEqual([owner.id]);
    });

    it('lets an unassigned member edit another author’s task and move it by default', async (): Promise<void> => {
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: outsider.id
      });
      await project.update({
        taskAttributeDefinitions: [
          { id: 'reviewed', name: 'Проверено', type: TaskAttributeType.Boolean }
        ]
      });
      const target = await persist(BoardColumn.build(), {
        title: 'Next',
        boardId: column.boardId
      });

      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'high', customAttributeChanges: { reviewed: true } },
        'date-outsider-token'
      ).expect(200);
      await request(app.getHttpServer())
        .patch(`/tasks/${task.id}/move`)
        .auth('date-outsider-token', { type: 'bearer' })
        .send({ columnId: target.id, order: 0 })
        .expect(200);

      await task.reload();
      expect(task.priority).toBe('high');
      expect(task.customAttributeValues).toEqual({ reviewed: true });
      expect(task.columnId).toBe(target.id);
    });

    it('opens attribute values to a configured executor without granting task management', async (): Promise<void> => {
      await assignExecutor(outsider);
      project.taskPermissions = {
        assignee: { canEditAttributes: true },
        responsible: { canEditAttributes: true }
      };
      project.taskAttributeDefinitions = [
        { id: 'reviewed', name: 'Проверено', type: TaskAttributeType.Boolean }
      ];
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        {
          customAttributeValues: { reviewed: true },
          description: '<p>Member description</p>'
        },
        'date-outsider-token'
      ).expect(200);
      expect((await task.reload()).customAttributeValues).toEqual({
        reviewed: true
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        {
          customAttributeValues: { reviewed: 'invalid boolean' }
        },
        'date-outsider-token'
      ).expect(400);
      await write(
        'put',
        `/tasks/${task.id}`,
        {
          customAttributeValues: {},
          title: 'Unauthorized title'
        },
        'date-outsider-token'
      ).expect(403);
      await write(
        'put',
        `/tasks/${task.id}`,
        {
          customAttributeValues: {},
          controllerIds: [outsider.id]
        },
        'date-outsider-token'
      ).expect(403);
      expect((await task.reload()).title).toBe('Existing task');
      expect(task.controllerIds).toEqual([owner.id]);
      project.taskPermissions = { assignee: { canEditAttributes: false } };
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeValues: {} },
        'date-outsider-token'
      ).expect(403);
    });

    it('lets a configured executor change standard attributes and validates them with the existing rules', async (): Promise<void> => {
      await assignExecutor(outsider);
      project.taskPermissions = {
        assignee: { canEditAttributes: true },
        responsible: { canEditAttributes: true }
      };
      await project.save();

      const values: Partial<CreateTaskDto> = {
        linkedEntity: {
          type: TaskEntityType.Part,
          id: 123,
          name: 'Member part',
          designation: ''
        },
        priority: 'high',
        approvalStatus: 'yes',
        startDate: '2026-10-11T00:00:00.000Z',
        dueDate: '2026-10-21T00:00:00.000Z',
        tagIds: []
      };
      await write(
        'put',
        `/tasks/${task.id}`,
        values,
        'date-outsider-token'
      ).expect(200);
      const saved = await task.reload();
      expect(saved.priority).toBe('high');
      expect(saved.approvalStatus).toBe('yes');
      expect(saved.linkedEntity?.id).toBe(123);
      expect(saved.startDate.toISOString()).toBe(values.startDate);
      expect(saved.dueDate.toISOString()).toBe(values.dueDate);
      expect(
        await TaskAssignee.count({
          where: { taskId: task.id, userId: outsider.id }
        })
      ).toBe(1);
      expect(saved.controllerIds).toEqual([owner.id]);
      expect(ws.emitTaskUpdated).toHaveBeenCalled();

      await write(
        'put',
        `/tasks/${task.id}`,
        { dueDate: '2026-10-01T00:00:00Z' },
        'date-outsider-token'
      ).expect(400);
      await write(
        'put',
        `/tasks/${task.id}`,
        { assigneeIds: [secondExecutor.id] },
        'date-outsider-token'
      ).expect(403);
      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'low', controllerIds: [outsider.id] },
        'date-outsider-token'
      ).expect(403);
      expect((await task.reload()).priority).toBe('high');

      project.taskPermissions = { assignee: { canEditAttributes: false } };
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'low' },
        'date-outsider-token'
      ).expect(403);
      await write('put', `/tasks/${task.id}`, { priority: 'low' }).expect(200);
    });

    it('lets a configured executor attach and detach a parent with the existing hierarchy checks', async (): Promise<void> => {
      await assignExecutor(outsider);
      await project.update({
        taskPermissions: { assignee: { canEditAttributes: false } }
      });
      const parent = await persist(Task.build(), {
        title: 'Parent',
        taskNumber: 2,
        columnId: column.id,
        createdById: owner.id
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { parentTaskId: parent.id },
        'date-outsider-token'
      ).expect(403);
      await persist(TaskAssignee.build(), {
        taskId: parent.id,
        userId: outsider.id
      });
      project.taskPermissions = {
        assignee: { canEditAttributes: true },
        responsible: { canEditAttributes: true }
      };
      await project.save();

      await write(
        'put',
        `/tasks/${task.id}`,
        { parentTaskId: task.id },
        'date-outsider-token'
      ).expect(400);
      await write(
        'put',
        `/tasks/${task.id}`,
        { parentTaskId: parent.id },
        'date-outsider-token'
      ).expect(200);
      expect((await task.reload()).parentTaskId).toBe(parent.id);
      await write(
        'put',
        `/tasks/${parent.id}`,
        { parentTaskId: task.id },
        'date-outsider-token'
      ).expect(400);
      await write(
        'put',
        `/tasks/${task.id}`,
        { parentTaskId: null },
        'date-outsider-token'
      ).expect(200);
      expect((await task.reload()).parentTaskId).toBeNull();
      expect(task.controllerIds).toEqual([owner.id]);
      project.taskPermissions = { assignee: { canEditAttributes: false } };
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        { parentTaskId: parent.id },
        'date-outsider-token'
      ).expect(403);
    });

    it('does not grant project access when attribute editing is open', async (): Promise<void> => {
      project.taskPermissions = {
        assignee: { canEditAttributes: true },
        responsible: { canEditAttributes: true }
      };
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        { customAttributeValues: {} },
        'date-outsider-token'
      ).expect(404);
      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'high' },
        'date-outsider-token'
      ).expect(404);
    });

    it('assigns the author as controller for new tasks and subtasks', async (): Promise<void> => {
      expect(task.controllerIds).toEqual([owner.id]);
      for (const path of [
        `/columns/${column.id}/tasks`,
        `/tasks/${task.id}/subtasks`
      ]) {
        const result = await write('post', path, {
          title: 'Controlled task'
        }).expect(201);
        expect(result.body.controllerIds).toEqual([owner.id]);
      }
    });

    it('transfers creator permissions to controllers while retaining authorship and shared description access', async (): Promise<void> => {
      await assignExecutor(secondExecutor);
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: owner.id
      });
      await write('put', `/tasks/${task.id}`, {
        controllerIds: [owner.id, secondExecutor.id]
      }).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { title: 'Controller update' },
        'date-second-executor-token'
      ).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { controllerIds: [secondExecutor.id] },
        'date-second-executor-token'
      ).expect(200);
      await write('put', `/tasks/${task.id}`, {
        title: 'Revoked author update'
      }).expect(403);
      await write('put', `/tasks/${task.id}`, {
        controllerIds: [owner.id]
      }).expect(403);
      await write('put', `/tasks/${task.id}`, {
        description: '<p>Shared description</p>'
      }).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { dueDate: '2026-10-25T00:00:00Z' },
        'date-second-executor-token'
      ).expect(200);
      await task.reload();
      expect(task.createdById).toBe(owner.id);
      expect(task.controllerIds).toEqual([secondExecutor.id]);
      await project.update({
        taskPermissions: { otherMember: { moveFromColumnIds: [] } }
      });
      await column.update({
        movePermission: ColumnMovePermission.CreatorsOnly
      });
      const targetColumn = await persist(BoardColumn.build(), {
        title: 'Controller target',
        boardId: column.boardId
      });
      await request(app.getHttpServer())
        .patch(`/tasks/${task.id}/move`)
        .auth('date-owner-token', { type: 'bearer' })
        .send({ columnId: targetColumn.id, order: 0 })
        .expect(403);
      await request(app.getHttpServer())
        .patch(`/tasks/${task.id}/move`)
        .auth('date-second-executor-token', { type: 'bearer' })
        .send({ columnId: targetColumn.id, order: 0 })
        .expect(200);
      const history = await ActivityEvent.findAll({
        where: { entityId: String(task.id) }
      });
      expect(
        history.some(event =>
          event.changes.some(
            change =>
              change.field === 'controllerIds' &&
              JSON.stringify(change.after) ===
                JSON.stringify([secondExecutor.id])
          )
        )
      ).toBe(true);
    });

    it.each([[], null, [0], [1, 1]])(
      'rejects an invalid controller list without changing the task: %j',
      async (controllerIds): Promise<void> => {
        const response = await request(app.getHttpServer())
          .put(`/tasks/${task.id}`)
          .auth('date-owner-token', { type: 'bearer' })
          .send({ controllerIds });
        expect(response.status).toBe(400);
        expect((await task.reload()).controllerIds).toEqual([owner.id]);
      }
    );

    it('rejects controllers outside the project and an attempted self-promotion', async (): Promise<void> => {
      await write('put', `/tasks/${task.id}`, {
        controllerIds: [outsider.id]
      }).expect(400);
      await assignExecutor(secondExecutor);
      await write(
        'put',
        `/tasks/${task.id}`,
        { controllerIds: [secondExecutor.id] },
        'date-second-executor-token'
      ).expect(403);
      expect((await task.reload()).controllerIds).toEqual([owner.id]);
    });

    it('serializes concurrent transfers so a revoked controller cannot overwrite the winner', async (): Promise<void> => {
      await assignExecutor(secondExecutor);
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: owner.id
      });
      await write('put', `/tasks/${task.id}`, {
        controllerIds: [owner.id, secondExecutor.id]
      }).expect(200);
      const responses = await Promise.all([
        write('put', `/tasks/${task.id}`, { controllerIds: [owner.id] }),
        write(
          'put',
          `/tasks/${task.id}`,
          { controllerIds: [secondExecutor.id] },
          'date-second-executor-token'
        )
      ]);
      expect(responses.map(result => result.status).sort()).toEqual([200, 403]);
      expect((await task.reload()).controllerIds).toHaveLength(1);
    });

    it.each(Object.values(TaskEntityType))(
      'persists a selected %s for tasks and subtasks, replaces it and records clearing without changing other fields',
      async (type): Promise<void> => {
        const linkedEntity = {
          type,
          id: 12,
          name: 'Selected production',
          designation: 'QA-12'
        };
        for (const path of [
          `/columns/${column.id}/tasks`,
          `/tasks/${task.id}/subtasks`
        ]) {
          const created = await write('post', path, {
            title: 'Linked task',
            linkedEntity
          }).expect(201);
          expect((await Task.findByPk(created.body.id))?.linkedEntity).toEqual(
            linkedEntity
          );
          expect(
            (
              await request(app.getHttpServer())
                .get(`/tasks/${created.body.id}`)
                .auth('date-owner-token', { type: 'bearer' })
                .expect(200)
            ).body.linkedEntity
          ).toEqual(linkedEntity);
        }
        await write('put', `/tasks/${task.id}`, { linkedEntity }).expect(200);
        const next = { ...linkedEntity, id: 13, name: 'Replacement' };
        await write('put', `/tasks/${task.id}`, { linkedEntity: next }).expect(
          200
        );
        await write('put', `/tasks/${task.id}`, { priority: 'high' }).expect(
          200
        );
        expect((await task.reload()).linkedEntity).toEqual(next);
        await write('put', `/tasks/${task.id}`, { linkedEntity: null }).expect(
          200
        );
        expect((await task.reload()).linkedEntity).toBeNull();
        expect(task.title).toBe('Existing task');
        const last = await ActivityEvent.findOne({
          where: { entityId: String(task.id) },
          order: [['id', 'DESC']]
        });
        expect(last?.changes).toEqual([
          { field: 'linkedEntity', before: next, after: null }
        ]);
      }
    );

    it.each([
      { value: { type: 'material', id: 1, name: 'Invalid', designation: '' } },
      { value: { type: 'product', id: 0, name: 'Invalid', designation: '' } },
      { value: { type: 'cbed', id: '1', name: 'Invalid', designation: '' } },
      { value: { type: 'detal', id: 1, name: '', designation: '' } },
      {
        value: { type: 'detal', id: 1, name: 'x'.repeat(513), designation: '' }
      },
      { value: [] },
      { value: 'invalid' }
    ])(
      'rejects an invalid linked entity through the existing HTTP validation: %p',
      async ({ value }): Promise<void> => {
        await request(app.getHttpServer())
          .put(`/tasks/${task.id}`)
          .auth('date-owner-token', { type: 'bearer' })
          .send({ linkedEntity: value })
          .expect(400);
        expect((await task.reload()).linkedEntity).toBeNull();
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it('lets each current executor update the start date and records the real actor without changing the deadline', async (): Promise<void> => {
      await assignExecutor(outsider);
      await assignExecutor(secondExecutor);
      for (const [index, [token, actor]] of (
        [
          ['date-outsider-token', outsider],
          ['date-second-executor-token', secondExecutor]
        ] as const
      ).entries()) {
        await write(
          'put',
          `/tasks/${task.id}`,
          { startDate: `2026-10-${12 + index}T00:00:00Z` },
          token
        ).expect(200);
        const last = await ActivityEvent.findOne({
          where: { entityId: String(task.id) },
          order: [['id', 'DESC']]
        });
        expect(last?.actorUserId).toBe(actor.id);
        expect(last?.changes.map(change => change.field)).toEqual([
          'startDate'
        ]);
      }
      expect((await task.reload()).startDate.toISOString()).toBe(
        '2026-10-13T00:00:00.000Z'
      );
      expect(task.dueDate.toISOString()).toBe('2026-10-20T00:00:00.000Z');
      expect(task.createdById).toBe(owner.id);
    });

    it.each(['task', 'subtask'])(
      'denies an assigned noncreator changing the %s deadline on its own',
      async (kind): Promise<void> => {
        await project.update({
          taskPermissions: { assignee: { canEditAttributes: false } }
        });
        await assignExecutor(outsider);
        const target =
          kind === 'task'
            ? task
            : await persist(Task.build(), {
                title: 'Executor subtask',
                taskNumber: 2,
                columnId: column.id,
                parentTaskId: task.id,
                createdById: owner.id,
                startDate: new Date('2026-10-10T00:00:00Z'),
                dueDate: new Date('2026-10-20T00:00:00Z')
              });

        if (kind === 'subtask') {
          await persist(TaskAssignee.build(), {
            taskId: target.id,
            userId: outsider.id
          });
        }

        const before = target.toJSON();

        for (const dueDate of ['2026-10-23T00:00:00Z', null]) {
          await write(
            'put',
            `/tasks/${target.id}`,
            { dueDate },
            'date-outsider-token'
          ).expect(403);
        }

        expect((await target.reload()).toJSON()).toEqual(before);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(0);
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it.each([
      { title: 'Other title' },
      { priority: 'high' },
      { dueDate: '2026-10-23T00:00:00Z' },
      { assigneeIds: [] },
      { tagIds: [] },
      { approvalStatus: 'yes' },
      { customAttributeValues: {} },
      {
        linkedEntity: {
          type: 'product',
          id: 1,
          name: 'Product',
          designation: ''
        }
      },
      { linkedEntity: null },
      { parentTaskId: null }
    ])(
      'denies executor changes to protected fields, including description and date in the same patch: %p',
      async (protectedPatch): Promise<void> => {
        await project.update({
          taskPermissions: { assignee: { canEditAttributes: false } }
        });
        await assignExecutor(outsider);
        const before = task.toJSON();
        await request(app.getHttpServer())
          .put(`/tasks/${task.id}`)
          .auth('date-outsider-token', { type: 'bearer' })
          .send({
            ...protectedPatch,
            description: '<p>Must not be saved</p>',
            startDate: '2026-10-12T00:00:00Z'
          })
          .expect(403);
        expect((await task.reload()).toJSON()).toEqual(before);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(0);
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it.each(['task', 'subtask'])(
      'allows every current executor to edit the %s description, alone or with its start date, through normal history',
      async (kind): Promise<void> => {
        await assignExecutor(outsider);
        await assignExecutor(secondExecutor);
        const target =
          kind === 'task'
            ? task
            : await persist(Task.build(), {
                title: 'Child task',
                taskNumber: 2,
                columnId: column.id,
                parentTaskId: task.id,
                createdById: owner.id,
                description: '<p>Initial</p>',
                startDate: new Date('2026-10-10T00:00:00Z'),
                dueDate: new Date('2026-10-20T00:00:00Z')
              });
        if (kind === 'subtask') {
          for (const user of [outsider, secondExecutor]) {
            await persist(TaskAssignee.build(), {
              taskId: target.id,
              userId: user.id
            });
          }
        }
        const originalTitle = target.title;
        for (const [index, [token, actor]] of (
          [
            ['date-outsider-token', outsider],
            ['date-second-executor-token', secondExecutor]
          ] as const
        ).entries()) {
          const description = `<p>Executor ${index}</p><img src="/test.png">`;
          await write(
            'put',
            `/tasks/${target.id}`,
            {
              description,
              ...(index ? { startDate: '2026-10-13T00:00:00Z' } : {})
            },
            token
          ).expect(200);
          const saved = await target.reload();
          expect(saved.description).toBe(description);
          expect(saved.title).toBe(originalTitle);
          expect(saved.createdById).toBe(owner.id);
          const last = await ActivityEvent.findOne({
            where: { entityId: String(target.id) },
            order: [['id', 'DESC']]
          });
          expect(last?.actorUserId).toBe(actor.id);
          expect(
            last?.changes.some(change => change.field === 'description')
          ).toBe(true);
        }
        // Очистка текста допустима; она не изменяет право на остальные поля.
        await write(
          'put',
          `/tasks/${target.id}`,
          { description: '' },
          'date-outsider-token'
        ).expect(200);
        expect((await target.reload()).description).toBe('');
        expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(3);
      }
    );

    it.each(['task', 'subtask'])(
      'allows an unassigned project member to edit and clear a %s description with normal history',
      async (kind): Promise<void> => {
        await persist(ProjectMember.build(), {
          projectId: project.id,
          userId: outsider.id
        });

        const target =
          kind === 'task'
            ? task
            : await persist(Task.build(), {
                title: 'Unassigned child',
                taskNumber: 2,
                columnId: column.id,
                parentTaskId: task.id,
                createdById: owner.id
              });
        const before = target.toJSON();

        expect(await TaskAssignee.count({ where: { taskId: target.id } })).toBe(
          0
        );

        for (const description of ['<p>Text from a project member</p>', '']) {
          await write(
            'put',
            `/tasks/${target.id}`,
            { description },
            'date-outsider-token'
          ).expect(200);

          const response = await request(app.getHttpServer())
            .get(`/tasks/${target.id}`)
            .auth('date-outsider-token', { type: 'bearer' })
            .expect(200);

          expect(response.body.description).toBe(description);
          expect(response.body.title).toBe(before.title);
          expect(response.body.createdById).toBe(owner.id);
          expect((await target.reload()).dueDate).toEqual(before.dueDate);
          expect(target.startDate).toEqual(before.startDate);

          const history = await ActivityEvent.findOne({
            where: { entityId: String(target.id) },
            order: [['id', 'DESC']]
          });

          expect(history?.actorUserId).toBe(outsider.id);
          expect(
            history?.changes.some(change => change.field === 'description')
          ).toBe(true);
        }

        expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(2);
      }
    );

    it.each([
      { title: 'Other title' },
      { startDate: '2026-10-12T00:00:00Z' },
      { dueDate: '2026-10-23T00:00:00Z' }
    ])(
      'rejects a member description patch mixed with protected fields: %p',
      async (protectedPatch): Promise<void> => {
        await project.update({
          taskPermissions: { otherMember: { canEditAttributes: false } }
        });
        await persist(ProjectMember.build(), {
          projectId: project.id,
          userId: outsider.id
        });

        const before = task.toJSON();

        await write(
          'put',
          `/tasks/${task.id}`,
          { description: '<p>Must not be saved</p>', ...protectedPatch },
          'date-outsider-token'
        ).expect(403);

        expect((await task.reload()).toJSON()).toEqual(before);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(0);
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it('denies description writes without authentication, project access or an active task', async (): Promise<void> => {
      await request(app.getHttpServer())
        .put(`/tasks/${task.id}`)
        .send({ description: '<p>No session</p>' })
        .expect(401);

      await write(
        'put',
        `/tasks/${task.id}`,
        { description: '<p>No access</p>' },
        'date-outsider-token'
      ).expect(404);
      await assignExecutor(outsider);
      await task.destroy();
      await write(
        'put',
        `/tasks/${task.id}`,
        { description: '<p>Archived</p>' },
        'date-outsider-token'
      ).expect(404);

      expect(
        await ActivityEvent.count({ where: { projectId: project.id } })
      ).toBe(0);
      expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
    });

    it('allows description editing in a child without inheriting start-date permission from its parent', async (): Promise<void> => {
      await project.update({
        taskPermissions: { otherMember: { canEditAttributes: false } }
      });
      await assignExecutor(outsider);
      const child = await persist(Task.build(), {
        title: 'Child task',
        taskNumber: 2,
        columnId: column.id,
        parentTaskId: task.id,
        createdById: owner.id
      });
      await write(
        'put',
        `/tasks/${child.id}`,
        { description: '<p>Child description</p>' },
        'date-outsider-token'
      ).expect(200);

      await write(
        'put',
        `/tasks/${child.id}`,
        { startDate: '2026-10-12T00:00:00Z' },
        'date-outsider-token'
      ).expect(403);

      expect((await child.reload()).description).toBe(
        '<p>Child description</p>'
      );
      expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(1);
    });

    it('keeps description editing after assignment removal but denies it after project access removal', async (): Promise<void> => {
      await assignExecutor(outsider);
      await TaskAssignee.destroy({
        where: { taskId: task.id, userId: outsider.id }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { description: '<p>Still a project member</p>' },
        'date-outsider-token'
      ).expect(200);

      const before = (await task.reload()).toJSON();

      await ProjectMember.destroy({
        where: { projectId: project.id, userId: outsider.id }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { description: '<p>Removed access</p>' },
        'date-outsider-token'
      ).expect(404);
      expect((await task.reload()).toJSON()).toEqual(before);
      expect(
        await ActivityEvent.count({ where: { projectId: project.id } })
      ).toBe(1);
      expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(1);
    });

    it('saves an executor description and a delayed start without moving the due date', async (): Promise<void> => {
      await assignExecutor(outsider);

      await write(
        'put',
        `/tasks/${task.id}`,
        {
          description: '<p>Delayed start</p>',
          startDate: '2026-10-21T00:00:00Z'
        },
        'date-outsider-token'
      ).expect(200);

      await task.reload();
      expect(task.description).toBe('<p>Delayed start</p>');
      expect(task.startDate.toISOString()).toBe('2026-10-21T00:00:00.000Z');
      expect(task.dueDate.toISOString()).toBe('2026-10-20T00:00:00.000Z');
      expect(
        await ActivityEvent.count({ where: { projectId: project.id } })
      ).toBe(1);
      expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(1);
    });

    it('allows a creator who is not project owner to update all fields without being an executor', async (): Promise<void> => {
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: outsider.id
      });
      task.createdById = outsider.id;
      task.controllerIds = [outsider.id];
      await task.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        {
          title: 'Creator edit',
          description: '<p>Creator description</p>',
          priority: 'high',
          startDate: '2026-10-11T00:00:00Z',
          dueDate: '2026-10-23T00:00:00Z',
          approvalStatus: 'yes',
          customAttributeValues: {},
          assigneeIds: [],
          tagIds: []
        },
        'date-outsider-token'
      ).expect(200);
      expect((await task.reload()).title).toBe('Creator edit');
      expect(task.createdById).toBe(outsider.id);
      await write('put', `/tasks/${task.id}`, {
        title: 'Owner override'
      }).expect(403);
      await write('put', `/tasks/${task.id}`, {
        dueDate: '2026-10-24T00:00:00Z'
      }).expect(200);
    });

    it('rejects an unassigned participant and a removed executor without changing date/history', async (): Promise<void> => {
      await project.update({
        taskPermissions: { otherMember: { canEditAttributes: false } }
      });
      await assignExecutor(outsider);
      await TaskAssignee.destroy({
        where: { taskId: task.id, userId: outsider.id }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { startDate: '2026-10-12T00:00:00Z' },
        'date-outsider-token'
      ).expect(403);
      expect((await task.reload()).startDate.toISOString()).toBe(
        '2026-10-10T00:00:00.000Z'
      );
      expect(
        await ActivityEvent.count({ where: { projectId: project.id } })
      ).toBe(0);
    });

    it('returns the real creator and current executors for inline subtask fields', async (): Promise<void> => {
      await assignExecutor(outsider);
      const child = await persist(Task.build(), {
        title: 'Executor subtask',
        taskNumber: 2,
        columnId: column.id,
        parentTaskId: task.id,
        createdById: outsider.id
      });
      await persist(TaskAssignee.build(), {
        taskId: child.id,
        userId: owner.id
      });

      const response = await request(app.getHttpServer())
        .get(`/tasks/${task.id}`)
        .auth('date-owner-token', { type: 'bearer' })
        .expect(200);

      expect(response.body.subtasks).toHaveLength(1);
      expect(response.body.subtasks[0]).toMatchObject({
        id: child.id,
        createdById: outsider.id,
        assignees: [{ taskId: child.id, userId: owner.id }]
      });
    });

    it('denies a delayed start to an executor whose project access was removed', async (): Promise<void> => {
      await assignExecutor(outsider);
      const before = task.toJSON();

      await ProjectMember.destroy({
        where: { projectId: project.id, userId: outsider.id }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { startDate: '2026-10-21T00:00:00Z' },
        'date-outsider-token'
      ).expect(404);

      expect((await task.reload()).toJSON()).toEqual(before);
      expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
    });

    it.each(['task', 'subtask'])(
      'rejects reversed %s creation before numbers, ordering, history and broadcasts change',
      async kind => {
        const path =
          kind === 'task'
            ? `/columns/${column.id}/tasks`
            : `/tasks/${task.id}/subtasks`;
        const response = await write('post', path, {
          title: 'Invalid task',
          startDate: '2026-10-12T00:00:00Z',
          dueDate: '2026-10-11T00:00:00Z'
        }).expect(400);

        expect(response.body.message).toBe(errorMessage);
        expect(await Task.count({ where: { columnId: column.id } })).toBe(1);
        expect((await project.reload()).taskCounter).toBe(1);
        expect((await task.reload()).order).toBe(0);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(0);
        expect(ws.emitTaskCreated).not.toHaveBeenCalled();
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it.each([
      { dueDate: '2026-10-09T00:00:00Z' },
      { startDate: '2026-10-14T00:00:00Z', dueDate: '2026-10-13T00:00:00Z' }
    ])(
      'validates the effective pair for a partial update %j without saving other fields',
      async dates => {
        const updatedAt = task.updatedAt.getTime();
        const response = await write('put', `/tasks/${task.id}`, {
          ...dates,
          title: 'Must not be saved'
        }).expect(400);

        expect(response.body.message).toBe(errorMessage);
        await task.reload();
        expect(task.title).toBe('Existing task');
        expect(task.startDate.toISOString()).toBe('2026-10-10T00:00:00.000Z');
        expect(task.dueDate.toISOString()).toBe('2026-10-20T00:00:00.000Z');
        expect(task.updatedAt.getTime()).toBe(updatedAt);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(0);
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it.each(['task', 'subtask'])(
      'allows equal dates for %s creation and emits the normal history',
      async kind => {
        const path =
          kind === 'task'
            ? `/columns/${column.id}/tasks`
            : `/tasks/${task.id}/subtasks`;
        const response = await write('post', path, {
          title: 'Same day task',
          startDate: '2026-10-12T00:00:00+03:00',
          dueDate: '2026-10-11T21:00:00Z'
        }).expect(201);
        const saved = await Task.findByPk(response.body.id);

        expect(saved?.startDate.getTime()).toBe(saved?.dueDate.getTime());
        expect(saved?.parentTaskId).toBe(kind === 'subtask' ? task.id : null);
        expect(
          await ActivityEvent.count({ where: { projectId: project.id } })
        ).toBe(kind === 'subtask' ? 2 : 1);
        expect(ws.emitTaskCreated).toHaveBeenCalledTimes(1);
      }
    );

    it.each(['task', 'subtask'])(
      'preserves default dates for %s creation without supplied dates',
      async kind => {
        const path =
          kind === 'task'
            ? `/columns/${column.id}/tasks`
            : `/tasks/${task.id}/subtasks`;
        const response = await write('post', path, {
          title: 'Default dates'
        }).expect(201);
        const saved = await Task.findByPk(response.body.id);

        expect(saved?.startDate).toBeInstanceOf(Date);
        expect(saved?.dueDate.getTime()).toBe(saved?.startDate.getTime());
      }
    );

    it('allows moving the whole valid range forward and records both fields', async (): Promise<void> => {
      await write('put', `/tasks/${task.id}`, {
        startDate: '2026-10-21T00:00:00Z',
        dueDate: '2026-10-21T00:00:00Z'
      }).expect(200);
      await task.reload();

      expect(task.startDate.getTime()).toBe(task.dueDate.getTime());
      const events = await ActivityEvent.findAll({
        where: { projectId: project.id }
      });
      expect(events).toHaveLength(1);
      expect(events[0].changes.map(change => change.field)).toEqual([
        'dueDate',
        'startDate'
      ]);
      expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(1);
    });

    it('does not repair historical dates or block edits unrelated to them', async (): Promise<void> => {
      await task.update({ dueDate: new Date('2026-10-09T00:00:00Z') });
      await write('put', `/tasks/${task.id}`, {
        title: 'Unrelated edit'
      }).expect(200);
      await task.reload();

      expect(task.title).toBe('Unrelated edit');
      expect(task.dueDate.toISOString()).toBe('2026-10-09T00:00:00.000Z');
      await write('put', `/tasks/${task.id}`, {
        dueDate: '2026-10-10T00:00:00Z'
      }).expect(200);
    });

    it('checks access before exposing date validation and rejects malformed dates through the DTO', async (): Promise<void> => {
      await write(
        'put',
        `/tasks/${task.id}`,
        { dueDate: '2026-10-01' },
        'date-outsider-token'
      ).expect(404);
      await write('put', `/tasks/${task.id}`, { dueDate: 'not-a-date' }).expect(
        400
      );
      expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
    });

    it('persists optional minute norms and responsible users through the canonical task endpoints', async (): Promise<void> => {
      await assignExecutor(outsider);
      const created = await write('post', `/columns/${column.id}/tasks`, {
        title: 'Planned task',
        responsibleIds: [outsider.id],
        timeNormMinutes: 90
      }).expect(201);
      expect(created.body).toMatchObject({
        responsibleIds: [outsider.id],
        timeNormMinutes: 90,
        controllerIds: [owner.id]
      });
      const child = await write('post', `/tasks/${created.body.id}/subtasks`, {
        title: 'Planned subtask',
        responsibleIds: [outsider.id],
        timeNormMinutes: 15
      }).expect(201);
      expect(child.body).toMatchObject({
        responsibleIds: [outsider.id],
        timeNormMinutes: 15
      });
      await write('put', `/tasks/${created.body.id}`, {
        timeNormMinutes: null,
        responsibleIds: []
      }).expect(200);
      expect(await Task.findByPk(created.body.id)).toMatchObject({
        responsibleIds: [],
        timeNormMinutes: null
      });
      expect(task.timeNormMinutes).toBeNull();
      const history = await ActivityEvent.findAll({
        where: { projectId: project.id, entityId: String(created.body.id) }
      });
      expect(
        history.flatMap(event => event.changes.map(change => change.field))
      ).toEqual(expect.arrayContaining(['responsibleIds', 'timeNormMinutes']));
    });

    it.each([-1, 0, 1.5, 2147483648, '90'])(
      'rejects an invalid norm %j without changing the task',
      async (value): Promise<void> => {
        await request(app.getHttpServer())
          .put(`/tasks/${task.id}`)
          .auth('date-owner-token', { type: 'bearer' })
          .send({ timeNormMinutes: value })
          .expect(400);
        expect((await task.reload()).timeNormMinutes).toBeNull();
        expect(ws.emitTaskUpdated).not.toHaveBeenCalled();
      }
    );

    it('validates responsible membership and refuses archived users', async (): Promise<void> => {
      await write('put', `/tasks/${task.id}`, {
        responsibleIds: [outsider.id]
      }).expect(400);
      await assignExecutor(outsider);
      await write('put', `/tasks/${task.id}`, {
        responsibleIds: [outsider.id, outsider.id]
      }).expect(400);
      await outsider.update({ ban: true });
      try {
        await write('put', `/tasks/${task.id}`, {
          responsibleIds: [outsider.id]
        }).expect(400);
      } finally {
        await outsider.update({ ban: false });
      }
      expect((await task.reload()).responsibleIds).toEqual([]);
    });

    it('lets responsibles change executors but forbids granting either management role', async (): Promise<void> => {
      await assignExecutor(outsider);
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: secondExecutor.id
      });
      await write('put', `/tasks/${task.id}`, {
        responsibleIds: [outsider.id]
      }).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { assigneeIds: [secondExecutor.id] },
        'date-outsider-token'
      ).expect(200);
      for (const payload of [
        { responsibleIds: [outsider.id, secondExecutor.id] },
        { controllerIds: [outsider.id] },
        { assigneeIds: [], responsibleIds: [] }
      ]) {
        await write(
          'put',
          `/tasks/${task.id}`,
          payload,
          'date-outsider-token'
        ).expect(403);
      }
      expect((await task.reload()).responsibleIds).toEqual([outsider.id]);
      expect(
        await TaskAssignee.findAll({ where: { taskId: task.id } })
      ).toEqual([expect.objectContaining({ userId: secondExecutor.id })]);
      project.taskPermissions = {
        assignee: { canEditAttributes: true },
        responsible: { canEditAttributes: true }
      };
      await project.save();
      await write(
        'put',
        `/tasks/${task.id}`,
        { timeNormMinutes: 45 },
        'date-outsider-token'
      ).expect(200);
      await write(
        'put',
        `/tasks/${task.id}`,
        { assigneeIds: [outsider.id] },
        'date-second-executor-token'
      ).expect(403);
      await write('put', `/tasks/${task.id}`, { responsibleIds: [] }).expect(
        200
      );
      await write(
        'put',
        `/tasks/${task.id}`,
        { assigneeIds: [] },
        'date-outsider-token'
      ).expect(403);
    });

    it.each([
      null,
      ColumnStatus.Queued,
      ColumnStatus.InProgress,
      ColumnStatus.Completed,
      ColumnStatus.Archived
    ])('allows executors to move to %j', async (status): Promise<void> => {
      await assignExecutor(outsider);
      const target = await persist(BoardColumn.build(), {
        title: 'Target',
        boardId: column.boardId,
        status
      });
      await request(app.getHttpServer())
        .patch(`/tasks/${task.id}/move`)
        .auth('date-outsider-token', { type: 'bearer' })
        .send({ columnId: target.id, order: 0 })
        .expect(200);
      expect((await task.reload()).columnId).toBe(target.id);
    });

    it('applies project directions to archive and combines several roles instead of legacy column permissions', async (): Promise<void> => {
      await assignExecutor(outsider);
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: secondExecutor.id
      });
      const archive = await persist(BoardColumn.build(), {
        title: 'Archive',
        boardId: column.boardId,
        status: ColumnStatus.Archived
      });
      const movement = (token: string): request.Test =>
        request(app.getHttpServer())
          .patch(`/tasks/${task.id}/move`)
          .auth(token, { type: 'bearer' })
          .send({ columnId: archive.id, order: 0 });
      await project.update({
        taskPermissions: {
          assignee: { moveFromColumnIds: [column.id], moveToColumnIds: [] },
          responsible: { moveFromColumnIds: [], moveToColumnIds: [archive.id] },
          otherMember: { moveToColumnIds: [] }
        }
      });
      await movement('date-outsider-token').expect(403);
      await movement('date-second-executor-token').expect(403);
      expect((await task.reload()).columnId).toBe(column.id);

      await write('put', `/tasks/${task.id}`, {
        responsibleIds: [outsider.id]
      }).expect(200);
      await column.update({
        movePermission: ColumnMovePermission.CreatorsOnly
      });
      await movement('date-outsider-token').expect(200);
      expect((await task.reload()).columnId).toBe(archive.id);
    });

    it('blocks an archived-status column only while project rules exclude it', async (): Promise<void> => {
      await assignExecutor(outsider);
      const archive = await persist(BoardColumn.build(), {
        title: 'Archive',
        boardId: column.boardId,
        status: ColumnStatus.Archived
      });
      const movement = (): request.Test =>
        request(app.getHttpServer())
          .patch(`/tasks/${task.id}/move`)
          .auth('date-outsider-token', { type: 'bearer' })
          .send({ columnId: archive.id, order: 0 });

      await project.update({
        taskPermissions: { assignee: { moveToColumnIds: [column.id] } }
      });
      await movement().expect(403);
      await project.update({ taskPermissions: null });
      await movement().expect(200);
      expect((await task.reload()).columnId).toBe(archive.id);
    });

    it('requires a matching user and column in one creation group for tasks and subtasks', async (): Promise<void> => {
      await assignExecutor(outsider);
      await assignExecutor(secondExecutor);
      const allowed = await persist(BoardColumn.build(), {
        title: 'Other column',
        boardId: column.boardId
      });
      await project.update({
        taskPermissions: {
          createRules: [
            { userIds: [outsider.id], columnIds: [allowed.id] },
            { userIds: [secondExecutor.id], columnIds: [column.id] }
          ]
        }
      });

      await write(
        'post',
        `/columns/${column.id}/tasks`,
        { title: 'Denied' },
        'date-outsider-token'
      ).expect(403);
      await write(
        'post',
        `/columns/${allowed.id}/tasks`,
        { title: 'Allowed' },
        'date-outsider-token'
      ).expect(201);
      await write(
        'post',
        `/tasks/${task.id}/subtasks`,
        { title: 'Denied' },
        'date-outsider-token'
      ).expect(403);
      await write(
        'post',
        `/tasks/${task.id}/subtasks`,
        { title: 'Allowed' },
        'date-second-executor-token'
      ).expect(201);
      await write('post', `/columns/${allowed.id}/tasks`, {
        title: 'Owner not listed'
      }).expect(403);
      await project.update({ taskPermissions: { createRules: null } });
      await write(
        'post',
        `/columns/${column.id}/tasks`,
        { title: 'Open to participants' },
        'date-outsider-token'
      ).expect(201);
    });

    it('uses a single list of creators on all columns of each scope', async (): Promise<void> => {
      await assignExecutor(outsider);
      const sameBoardColumn = await persist(BoardColumn.build(), {
        title: 'Second column',
        boardId: column.boardId
      });
      const secondBoard = await persist(Board.build(), {
        title: 'Restricted board',
        projectId: project.id
      });
      const boardColumn = await persist(BoardColumn.build(), {
        title: 'Restricted column',
        boardId: secondBoard.id
      });
      await project.update({
        taskPermissions: {
          createUserIds: [outsider.id],
          boards: [{ boardId: secondBoard.id, createUserIds: [] }]
        }
      });

      const token = 'date-outsider-token';
      await write(
        'post',
        `/columns/${column.id}/tasks`,
        { title: 'Allowed' },
        token
      ).expect(201);
      await write(
        'post',
        `/columns/${sameBoardColumn.id}/tasks`,
        { title: 'Allowed too' },
        token
      ).expect(201);
      await write(
        'post',
        `/tasks/${task.id}/subtasks`,
        { title: 'Allowed child' },
        token
      ).expect(201);
      await write('post', `/columns/${column.id}/tasks`, {
        title: 'Owner not on list'
      }).expect(403);
      await write(
        'post',
        `/columns/${boardColumn.id}/tasks`,
        { title: 'Board denies creation' },
        token
      ).expect(403);
    });

    it('uses each board rules independently for exit, entry, creation and attribute editing', async (): Promise<void> => {
      await assignExecutor(outsider);
      const secondBoard = await persist(Board.build(), {
        title: 'Second policy',
        projectId: project.id
      });
      const target = await persist(BoardColumn.build(), {
        title: 'Target',
        boardId: secondBoard.id
      });
      const executorToken = 'date-outsider-token';
      const move = (): request.Test =>
        request(app.getHttpServer())
          .patch(`/tasks/${task.id}/move`)
          .auth(executorToken, { type: 'bearer' })
          .send({ columnId: target.id, order: 0 });
      const sourceRules = {
        boardId: column.boardId,
        assignee: { canEditAttributes: true, moveFromColumnIds: [column.id] },
        createRules: []
      };
      const targetRules = {
        boardId: secondBoard.id,
        assignee: { moveToColumnIds: [] }
      };

      await project.update({
        taskPermissions: { boards: [sourceRules, targetRules] }
      });
      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'high' },
        executorToken
      ).expect(200);
      await write(
        'post',
        `/columns/${column.id}/tasks`,
        { title: 'Blocked' },
        executorToken
      ).expect(403);
      await write(
        'post',
        `/tasks/${task.id}/subtasks`,
        { title: 'Blocked child' },
        executorToken
      ).expect(403);
      await write(
        'post',
        `/columns/${target.id}/tasks`,
        { title: 'Allowed' },
        executorToken
      ).expect(201);
      await move().expect(403);

      const allowingTarget = {
        ...targetRules,
        assignee: { moveToColumnIds: [target.id], canEditAttributes: false }
      };
      await project.update({
        taskPermissions: {
          boards: [
            { ...sourceRules, assignee: { moveFromColumnIds: [] } },
            allowingTarget
          ]
        }
      });
      await move().expect(403);
      expect((await task.reload()).columnId).toBe(column.id);

      // Доска без исключения снова использует общие разрешения проекта.
      await project.update({ taskPermissions: { boards: [allowingTarget] } });
      await move().expect(200);
      expect((await task.reload()).columnId).toBe(target.id);
      await write(
        'put',
        `/tasks/${task.id}`,
        { priority: 'low' },
        executorToken
      ).expect(403);
    });

    it('applies separate rules to project members without any role in the task', async (): Promise<void> => {
      await persist(ProjectMember.build(), {
        projectId: project.id,
        userId: outsider.id
      });
      const board = await persist(Board.build(), {
        title: 'Board for other project members',
        projectId: project.id
      });
      const target = await persist(BoardColumn.build(), {
        title: 'Allowed target',
        boardId: board.id
      });
      const token = 'date-outsider-token';
      const taskPath = `/tasks/${task.id}`;
      const move = (actorToken = token): request.Test =>
        request(app.getHttpServer())
          .patch(`${taskPath}/move`)
          .auth(actorToken, { type: 'bearer' })
          .send({ columnId: target.id, order: 0 });
      const otherMember = {
        moveFromColumnIds: [column.id],
        moveToColumnIds: null,
        canEditAttributes: true
      };

      await project.update({
        taskPermissions: {
          otherMember,
          boards: [{ boardId: board.id, otherMember: { moveToColumnIds: [] } }]
        }
      });
      await write('put', taskPath, { priority: 'high' }, token).expect(200);
      await write('put', taskPath, { title: 'Restricted' }, token).expect(403);
      await move().expect(403);

      await project.update({
        taskPermissions: {
          otherMember,
          boards: [
            {
              boardId: board.id,
              otherMember: {
                moveToColumnIds: [target.id],
                canEditAttributes: false
              }
            }
          ]
        }
      });
      await move('date-second-executor-token').expect(404);
      await move().expect(200);
      expect((await task.reload()).columnId).toBe(target.id);
      await write('put', taskPath, { priority: 'low' }, token).expect(403);

      await project.update({
        taskPermissions: { otherMember, assignee: { canEditAttributes: false } }
      });
      await write('put', taskPath, { priority: 'low' }, token).expect(200);
      await persist(TaskAssignee.build(), {
        taskId: task.id,
        userId: outsider.id
      });
      await write('put', taskPath, { priority: 'high' }, token).expect(403);
    });

    it('enforces an explicit controller attribute denial without removing title and assignment rights', async (): Promise<void> => {
      await project.update({
        taskPermissions: {
          controller: { canEditAttributes: false },
          responsible: { canEditAttributes: true }
        }
      });
      await write('put', `/tasks/${task.id}`, { priority: 'high' }).expect(403);
      await write('put', `/tasks/${task.id}`, {
        title: 'Still editable'
      }).expect(200);
      await task.update({ responsibleIds: [owner.id] });
      await write('put', `/tasks/${task.id}`, { priority: 'high' }).expect(200);
    });
    it('checks roles for every task moved between boards, including subtasks', async (): Promise<void> => {
      await assignExecutor(outsider);
      await project.update({
        taskPermissions: { otherMember: { moveFromColumnIds: [] } }
      });
      await task.update({ responsibleIds: [outsider.id] });
      const child = await persist(Task.build(), {
        title: 'Independent child control',
        taskNumber: 99,
        columnId: column.id,
        parentTaskId: task.id,
        createdById: owner.id
      });
      const targetBoard = await persist(Board.build(), {
        title: 'Second board',
        projectId: project.id
      });
      const archive = await persist(BoardColumn.build(), {
        title: 'Archive',
        boardId: targetBoard.id,
        status: ColumnStatus.Archived
      });
      const move = (): request.Test =>
        request(app.getHttpServer())
          .patch(`/tasks/${task.id}/move`)
          .auth('date-outsider-token', { type: 'bearer' })
          .send({ columnId: archive.id, order: 0 });
      await move().expect(403);
      expect((await task.reload()).columnId).toBe(column.id);
      expect((await child.reload()).columnId).toBe(column.id);
      await child.update({ responsibleIds: [outsider.id] });
      await move().expect(200);
      expect((await child.reload()).columnId).toBe(archive.id);
    });

    it('validates against the locked current pair for concurrent partial edits', async (): Promise<void> => {
      const responses = await Promise.all([
        write('put', `/tasks/${task.id}`, {
          startDate: '2026-10-18T00:00:00Z'
        }),
        write('put', `/tasks/${task.id}`, { dueDate: '2026-10-12T00:00:00Z' })
      ]);

      expect(responses.map(response => response.status).sort()).toEqual([
        200, 400
      ]);
      expect(
        responses.find(response => response.status === 400)?.body.message
      ).toBe(errorMessage);
      await task.reload();
      expect(task.dueDate.getTime()).toBeGreaterThanOrEqual(
        task.startDate.getTime()
      );
      expect(
        await ActivityEvent.count({ where: { projectId: project.id } })
      ).toBe(1);
      expect(ws.emitTaskUpdated).toHaveBeenCalledTimes(1);
    });
  }
);
