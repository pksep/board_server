import {
  BadRequestException,
  Injectable,
  Logger,
  Optional,
  ServiceUnavailableException
} from '@nestjs/common';
import { AmqpConnection } from '@golevelup/nestjs-rabbitmq';
import { QueryTypes } from 'sequelize';
import { Sequelize } from 'sequelize-typescript';
import { WsGateway } from '../ws/ws.gateway';
import { TaskActivityQueryDto } from './dto/task-activity-query.dto';
import { ReadTaskActivityDto } from './dto/read-task-activity.dto';
import {
  TaskActivityCounts,
  TaskActivityItem,
  TaskActivityPage,
  TaskActivityReadResult
} from './interfaces/task-activity.interface';

// Права собираются один раз для запроса, а не повторным сканированием участников каждой записи.
const ACCESSIBLE_PROJECTS = `WITH activity_accessible_projects AS (
  SELECT id FROM projects
  WHERE "deletedAt" IS NULL AND (
    created_by_id = :userId OR id IN (
      SELECT project_id FROM project_members WHERE user_id = :userId
    )
  )
)`;

// В том числе архивные задачи. Права проверяются заново, а не по старому получателю.
const FEED_FROM = `
  FROM activity_events e
  LEFT JOIN activity_event_recipients r ON r.event_id = e.id AND r.user_id = :userId
  JOIN tasks t ON t.id = e.entity_id::integer
  JOIN board_columns c ON c.id = t.column_id
  JOIN boards b ON b.id = c.board_id
  JOIN projects p ON p.id = e.project_id AND p."deletedAt" IS NULL
  JOIN projects destination ON destination.id = b.project_id AND destination."deletedAt" IS NULL
`;

const FEED_ACCESS = `
  e.entity_type = 'task'
  AND p.id IN (SELECT id FROM activity_accessible_projects)
  AND destination.id IN (SELECT id FROM activity_accessible_projects)
`;

@Injectable()
export class TaskActivityService {
  private readonly logger = new Logger(TaskActivityService.name);

  constructor(
    private sequelize: Sequelize,
    private ws: WsGateway,
    @Optional() private readonly broker?: AmqpConnection
  ) {}

  /** Читает ту же каноническую историю с личным либо общим отбором и двумя курсорами. */
  async getFeed(
    userId: number,
    query: TaskActivityQueryDto,
    erpId?: number
  ): Promise<TaskActivityPage> {
    if (query.afterId !== undefined && query.beforeId) {
      throw new BadRequestException('Используйте только один курсор истории');
    }
    const limit = query.limit ?? 50;
    const notifications = query.scope === 'notifications';
    let notificationSince: Record<string, string> | undefined;
    if (notifications) {
      notificationSince = {};
      if (Number.isSafeInteger(erpId) && erpId > 0) {
        if (!this.broker)
          throw new ServiceUnavailableException(
            'Настройки уведомлений недоступны'
          );
        try {
          notificationSince = await this.broker.request<Record<string, string>>(
            {
              exchange: 'erp',
              routingKey: 'board.notifications.preferences',
              payload: { userId: erpId },
              timeout: 3000
            }
          );
        } catch {
          throw new ServiceUnavailableException(
            'Настройки уведомлений недоступны'
          );
        }
      }
    }

    // Без подписок личная доставка пуста независимо от размера истории проекта.
    if (notificationSince && Object.keys(notificationSince).length === 0) {
      return {
        items: [],
        nextCursor: null,
        accessibleProjectIds: [],
        notificationSince
      };
    }

    const items = await this.sequelize.query<TaskActivityItem>(
      `
      ${ACCESSIBLE_PROJECTS}
      SELECT e.id, e.project_id AS "projectId", e.entity_id AS "entityId",
        e.entity_type AS "entityType", e.action_type AS "actionType",
        e.actor_user_id AS "actorUserId", e.changes, e."createdAt", r.read_at AS "readAt",
        (r.user_id IS NOT NULL AND (${notifications ? 'true' : 'r.history_visible'})) AS "isRecipient",
        r.notification_kind AS "notificationKind",
        e.metadata || jsonb_build_object('activityBoardId', b.id) AS metadata,
        CASE WHEN actor.id IS NULL THEN NULL ELSE jsonb_build_object(
          'id', actor.id, 'login', actor.login, 'initial', actor.initial, 'image', actor.image
        ) END AS actor,
        t.id AS "taskId", destination.id AS "taskProjectId",
        COALESCE(e.metadata->>'activityTaskTitle', t.title) AS "taskTitle",
        COALESCE((e.metadata->>'activityTaskNumber')::integer, t.task_number) AS "taskNumber",
        COALESCE(e.metadata->>'activityProjectPrefix', p.prefix) AS "projectPrefix"
      ${FEED_FROM}
      LEFT JOIN users actor ON actor.id = e.actor_user_id
      WHERE ${FEED_ACCESS}
        ${query.scope === 'mine' || !query.scope ? 'AND r.history_visible' : ''}
        ${
          notifications
            ? `AND r.user_id = :userId AND r.notification_kind IS NOT NULL
          AND (CAST(:preferences AS jsonb)->>r.notification_kind)::timestamptz
          <= COALESCE((e.metadata->>'commentCreatedAt')::timestamptz, e."createdAt")`
            : ''
        }
        ${query.beforeId ? 'AND e.id < :beforeId' : ''}
        ${query.afterId !== undefined ? 'AND e.id > :afterId' : ''}
      ORDER BY e.id ${query.afterId !== undefined ? 'ASC' : 'DESC'} LIMIT :limit
    `,
      {
        type: QueryTypes.SELECT,
        replacements: {
          userId,
          preferences: JSON.stringify(notificationSince ?? {}),
          beforeId: query.beforeId,
          afterId: query.afterId,
          limit: limit + 1
        }
      }
    );
    const hasNext = items.length > limit;
    const page = items.slice(0, limit);
    // Фоновый ответ также удаляет ранее показанные записи отозванных проектов.
    const accessible = await this.sequelize.query<{ id: number }>(
      `${ACCESSIBLE_PROJECTS} SELECT id FROM activity_accessible_projects`,
      { type: QueryTypes.SELECT, replacements: { userId } }
    );

    return {
      items: page,
      ...(notifications ? { notificationSince } : {}),
      nextCursor: hasNext ? page[page.length - 1].id : null,
      accessibleProjectIds: accessible.map(project => project.id)
    };
  }

  /** Считает непрочитанное одним запросом, независимо от количества проектов и задач. */
  async getCounts(userId: number): Promise<TaskActivityCounts> {
    const rows = await this.sequelize.query<{
      projectId: number;
      count: string;
    }>(
      `
      ${ACCESSIBLE_PROJECTS}
      SELECT e.project_id AS "projectId", count(*) AS count
      ${FEED_FROM}
      WHERE ${FEED_ACCESS} AND r.history_visible AND r.read_at IS NULL
      GROUP BY e.project_id
    `,
      { type: QueryTypes.SELECT, replacements: { userId } }
    );
    const projects: Record<string, number> = {};
    let total = 0;
    for (const row of rows) {
      projects[String(row.projectId)] = Number(row.count);
      total += Number(row.count);
    }

    return { total, projects };
  }

  /** Отмечает только события открытой задачи до показанного снимка, не более новые. */
  async markRead(
    userId: number,
    dto: ReadTaskActivityDto
  ): Promise<TaskActivityReadResult> {
    if (!!dto.taskId === !!dto.projectId) {
      throw new BadRequestException('Укажите задачу или проект для прочтения');
    }
    const marked = await this.sequelize.query<TaskActivityReadResult>(
      `
      ${ACCESSIBLE_PROJECTS}, marked AS (
        UPDATE activity_event_recipients recipient SET read_at = CURRENT_TIMESTAMP
        WHERE recipient.user_id = :userId AND recipient.read_at IS NULL
          AND recipient.event_id IN (
          SELECT e.id ${FEED_FROM}
          WHERE ${FEED_ACCESS} AND r.user_id = :userId
            AND ${dto.taskId ? 't.id = :taskId' : 'e.project_id = :projectId'}
            AND e.id <= COALESCE(:throughEventId, (SELECT MAX(id) FROM activity_events))
          )
        RETURNING recipient.event_id
      )
      SELECT COALESCE(MAX(event_id), 0)::integer AS "throughEventId" FROM marked
    `,
      {
        type: QueryTypes.SELECT,
        replacements: {
          userId,
          taskId: dto.taskId ?? null,
          projectId: dto.projectId ?? null,
          throughEventId: dto.throughEventId ?? null
        }
      }
    );
    try {
      this.ws.emitTaskActivityChanged([userId], true);
    } catch {
      this.logger.warn(
        'Task activity read-state realtime delivery unavailable'
      );
    }

    return marked[0];
  }
}
