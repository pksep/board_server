import { Injectable } from '@nestjs/common';
import { RabbitRPC } from '@golevelup/nestjs-rabbitmq';
import { QueryTypes } from 'sequelize';
import { Sequelize } from 'sequelize-typescript';
import { Public } from '../auth/public.decorator';
import {
  ActivityActionType,
  ActivityEntityType
} from './activity-events.constants';
import { ActivityEventsService } from './activity-events.service';

@Injectable()
export class TaskCommentConsumer {
  constructor(
    private readonly db: Sequelize,
    private readonly activity: ActivityEventsService
  ) {}

  /** Подтверждает комментарий ERP только после фиксации записи в истории задачи. */
  @Public()
  @RabbitRPC({
    exchange: 'erp',
    routingKey: 'board.task-comment.created',
    queue: 'board.task-comment.created'
  })
  async record(input: {
    commentId: string;
    taskId: number;
    authorErpId: number;
    createdAt: string;
  }): Promise<boolean> {
    if (
      !input ||
      !Number.isSafeInteger(input.taskId) ||
      input.taskId <= 0 ||
      !Number.isSafeInteger(input.authorErpId) ||
      input.authorErpId <= 0 ||
      typeof input.commentId !== 'string' ||
      !input.commentId ||
      input.commentId.length > 128 ||
      !Number.isFinite(Date.parse(input.createdAt))
    )
      return false;

    return this.db.transaction(async transaction => {
      const replacements = {
        ...input,
        authorErpId: String(input.authorErpId),
        taskKey: String(input.taskId)
      };
      // Блокировка задачи сериализует повторы подтверждения с изменениями назначений.
      const [task] = await this.db.query<{
        projectId: number;
        actorId: number;
      }>(
        `
        SELECT b.project_id AS "projectId", u.id AS "actorId"
        FROM tasks t JOIN board_columns c ON c.id = t.column_id
        JOIN boards b ON b.id = c.board_id JOIN projects p ON p.id = b.project_id
        JOIN users u ON u.erp_id = :authorErpId
        WHERE t.id = :taskId AND t."deletedAt" IS NULL AND p."deletedAt" IS NULL
          AND (p.created_by_id = u.id OR EXISTS (SELECT 1 FROM project_members pm
            WHERE pm.project_id = p.id AND pm.user_id = u.id))
        FOR UPDATE OF t`,
        { type: QueryTypes.SELECT, transaction, replacements }
      );
      if (!task) return true;

      const [recorded] = await this.db.query<{ id: number }>(
        `
        SELECT id FROM activity_events WHERE entity_type = 'task' AND entity_id = :taskKey
          AND action_type = 'commented' AND metadata->>'commentId' = :commentId LIMIT 1`,
        { type: QueryTypes.SELECT, transaction, replacements }
      );
      if (recorded) return true;

      await this.activity.create(
        {
          projectId: task.projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(input.taskId),
          actionType: ActivityActionType.Commented,
          actorUserId: task.actorId,
          metadata: {
            commentId: input.commentId,
            commentCreatedAt: input.createdAt
          }
        },
        { transaction }
      );

      return true;
    });
  }
}
