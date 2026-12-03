import { HttpException, HttpStatus, Injectable, Logger } from '@nestjs/common';
import { InjectModel } from '@nestjs/sequelize';
import { Sequelize } from 'sequelize-typescript';
import { Task } from './model/task.model';
import { TaskAssignee } from './model/task-assignee.model';
import { TaskTag } from './model/task-tag.model';
import { TaskAttachment } from './model/task-attachment.model';
import { CreateTaskDto } from './dto/create-task.dto';
import { CreateAttachmentDto } from './dto/create-attachment.dto';
import { UpdateTaskDto } from './dto/update-task.dto';
import { MoveTaskDto } from './dto/move-task.dto';
import { Project } from '../projects/model/project.model';
import { BoardColumn } from '../columns/model/board-column.model';
import {
  ColumnStatus,
  normalizeLegacyColumnStatus
} from '../columns/interfaces/column-status.interface';
import { Board } from '../boards/model/board.model';
import { User } from '../users/model/users.model';
import { ProjectTag } from '../tags/model/project-tag.model';
import { WsGateway } from '../ws/ws.gateway';
import { S3Service } from '../s3/s3.service';
import { v4 as uuidv4 } from 'uuid';
import {
  Op,
  QueryTypes,
  Transaction,
  FindOptions,
  IncludeOptions
} from 'sequelize';
import { ProjectAccessService } from '../projects/project-access.service';
import {
  canCreateProjectTask,
  canEditProjectTaskAttributes,
  canMoveProjectTask,
  getTaskPermissionsForBoard,
  type ProjectTaskRole
} from '../projects/utils/project-task-permissions';
import { ActivityEventsService } from '../activity-events/activity-events.service';
import {
  ActivityActionType,
  ActivityEntityType
} from '../activity-events/activity-events.constants';
import { ActivityHistoryQueryDto } from '../activity-events/dto/activity-history-query.dto';
import type { Request } from 'express';
import { TaskListQueryDto } from './dto/task-list-query.dto';
import {
  TaskAttributeType,
  TTaskAttributeValues
} from '../projects/interfaces/task-attribute.interface';
import { CreateTaskTimeEntryDto } from './dto/create-task-time-entry.dto';
import { TaskGanttQueryDto } from './dto/task-gantt-query.dto';
import { PersonalTaskQueryDto } from './dto/personal-task-query.dto';
import { ExecutorWorkloadQueryDto } from './dto/executor-workload-query.dto';
import type { ExecutorWorkloadTask } from './interfaces/executor-workload.interface';
import { TaskTimeReportQueryDto } from './dto/task-time-report-query.dto';
import type {
  TaskTimeReportEntry,
  TaskTimeReportPage,
  StandaloneTimeReportEntry,
  StandaloneTimeReportPage
} from './interfaces/task-time-report.interface';
import type {
  PersonalTaskColumnOption,
  PersonalTaskLocation,
  PersonalTaskPage
} from './interfaces/personal-task.interface';
import type {
  TaskGanttItem,
  TaskGanttSnapshot
} from './interfaces/task-gantt.interface';
import type { ProductionQueueWork } from './interfaces/production-queue-work.interface';
import type {
  TaskAccessContext,
  TaskColumnLocation
} from './interfaces/task-access-context.interface';

export interface TaskListPage {
  items: Task[];
  total: number;
  rootTotal?: number;
  limit: number;
  offset: number;
  hasMore: boolean;
}

interface TaskTimeEntryRecord {
  createdById: number;
  actorId: number;
  actorImage: string | null;
  actorInitial: string | null;
  actorLogin: string;
  comment: string | null;
  createdAt: Date | string;
  durationMinutes: number;
  id: number;
  taskId: number | null;
  userId: number;
}

export interface TaskTimeEntry {
  createdById: number;
  actor: {
    id: number;
    image: string | null;
    initial: string | null;
    login: string;
  };
  comment: string | null;
  createdAt: Date | string;
  durationMinutes: number;
  id: number;
  taskId: number | null;
  userId: number;
}

export interface TaskTimeEntryPage {
  items: TaskTimeEntry[];
  nextCursor: number | null;
  totalMinutes: number;
}

type TaskTimeEntryPageRecord = (TaskTimeEntryRecord | { id: null }) & {
  totalMinutes: number;
};

@Injectable()
export class TasksService {
  private readonly logger = new Logger(TasksService.name);

  /** Доверенный ERP worker читает только актуальные назначения и норму; при включении проверяет право изменения даты. */
  async getProductionQueueWork(
    resourceId: number,
    taskIds: number[],
    actorErpId?: number,
    includeAssigned = false,
    executorList?: 'all' | number[]
  ): Promise<ProductionQueueWork[]> {
    if (actorErpId) {
      const actor = await User.findOne({
        attributes: ['id'],
        where: { erpId: String(actorErpId), ban: false }
      });
      if (!actor)
        throw new HttpException(
          'Пользователь доски не найден',
          HttpStatus.FORBIDDEN
        );
      await this.sequelize.transaction(async transaction => {
        const context = await this.loadTaskAccessContext(
          taskIds,
          actor.id,
          transaction
        );
        for (const id of taskIds) {
          const task = await this.assertTaskAccess(
            id,
            actor.id,
            transaction,
            false,
            false,
            context
          );
          await this.assertCanEditTaskFields(
            task,
            { startDate: task.startDate?.toISOString() ?? null },
            actor.id,
            transaction,
            context
          );
        }
      });
    }
    return this.sequelize.query<ProductionQueueWork>(
      `SELECT task.id AS "taskId", task.title, COALESCE(task.time_norm_minutes, 0) AS "timeNormMinutes",
         task.due_date AS "dueDate", task.start_date AS "startDate",
         task.start_date_revision AS "startDateRevision"
       ${this.personalTaskSource({ scope: 'assigned' }, true)}
       AND (${this.productionInProgress()} AND task.time_norm_minutes > 0
         ${executorList === 'all' ? 'OR TRUE' : executorList?.length ? 'OR task.id IN (:executorList)' : ''})
       ${includeAssigned ? '' : 'AND task.id IN (:taskIds)'}
       ORDER BY task.id`,
      {
        replacements: {
          taskIds,
          executorList: Array.isArray(executorList) ? executorList : [],
          executorErpIds: [String(resourceId)]
        },
        type: QueryTypes.SELECT
      }
    );
  }

  /** Не требует существующей очереди ERP; архивы и состав проекта проверяются общим источником. */
  async getProductionQueueResourceIds(): Promise<number[]> {
    const rows = await this.sequelize.query<{ resourceId: number }>(
      `SELECT DISTINCT executor.erp_id::int AS "resourceId"
       ${this.personalTaskSource({ scope: 'assigned' }, true, true)}
       AND ${this.productionInProgress()}
       AND task.time_norm_minutes > 0 ORDER BY "resourceId"`,
      {
        type: QueryTypes.SELECT
      }
    );

    return rows.map(row => row.resourceId);
  }

  constructor(
    @InjectModel(Task) private taskRepository: typeof Task,
    @InjectModel(TaskAssignee) private assigneeRepository: typeof TaskAssignee,
    @InjectModel(TaskTag) private taskTagRepository: typeof TaskTag,
    @InjectModel(TaskAttachment)
    private attachmentRepository: typeof TaskAttachment,
    @InjectModel(Project) private projectRepository: typeof Project,
    @InjectModel(BoardColumn) private columnRepository: typeof BoardColumn,
    @InjectModel(Board) private boardRepository: typeof Board,
    private sequelize: Sequelize,
    private wsGateway: WsGateway,
    private s3Service: S3Service,
    private projectAccess: ProjectAccessService,
    private activityEvents: ActivityEventsService
  ) {}

  /** Получить boardId по columnId */
  private async getBoardIdByColumnId(
    columnId: number,
    transaction?: Transaction
  ): Promise<number> {
    const col = await this.columnRepository.findByPk(columnId, {
      attributes: ['boardId'],
      ...(transaction ? { transaction } : {})
    });
    return col?.boardId;
  }

  /** Возвращает проект колонки для операций, которым не нужны правила доски. */
  private async getProjectIdByColumnId(
    columnId: number,
    transaction?: Transaction
  ): Promise<number> {
    return (await this.getTaskPermissionLocation(columnId, transaction))
      .projectId;
  }

  /** Получает доску и проект колонки одним запросом для проверки прав задачи. */
  private async getTaskPermissionLocation(
    columnId: number,
    transaction?: Transaction
  ): Promise<{ projectId: number; boardId: number }> {
    const column = await this.columnRepository.findByPk(columnId, {
      include: [{ association: 'board', attributes: ['projectId'] }],
      ...(transaction ? { transaction } : {})
    });
    if (!column) {
      throw new HttpException('Колонка не найдена', HttpStatus.NOT_FOUND);
    }
    return { projectId: column.board.projectId, boardId: column.boardId };
  }

  /** Проверяет динамические значения задачи по актуальным настройкам проекта. */
  private async normalizeCustomAttributeValues(
    projectId: number,
    values: TTaskAttributeValues = {},
    transaction?: Transaction
  ): Promise<TTaskAttributeValues> {
    const project = await this.projectRepository.findByPk(projectId, {
      attributes: ['taskAttributeDefinitions'],
      transaction
    });
    if (!project) {
      throw new HttpException('Проект не найден', HttpStatus.NOT_FOUND);
    }

    const definitions = new Map(
      (project.taskAttributeDefinitions || []).map(definition => [
        definition.id,
        definition
      ])
    );
    const normalized: TTaskAttributeValues = {};
    const participantIds = new Set<number>();

    for (const [attributeId, value] of Object.entries(values)) {
      const definition = definitions.get(attributeId);
      if (!definition) {
        throw new HttpException(
          `Атрибут задачи «${attributeId}» отсутствует в проекте`,
          HttpStatus.BAD_REQUEST
        );
      }

      if (value === null || value === '') {
        normalized[attributeId] = null;
        continue;
      }

      switch (definition.type) {
        case TaskAttributeType.Boolean:
          if (typeof value !== 'boolean') {
            throw new HttpException(
              `Атрибут «${definition.name}» должен быть булевым`,
              HttpStatus.BAD_REQUEST
            );
          }
          normalized[attributeId] = value;
          break;
        case TaskAttributeType.Participants: {
          if (!Array.isArray(value)) {
            throw new HttpException(
              `Атрибут «${definition.name}» должен содержать список участников`,
              HttpStatus.BAD_REQUEST
            );
          }
          const ids = [...new Set(value.map(id => Number(id)))];
          if (ids.some(id => !Number.isInteger(id) || id <= 0)) {
            throw new HttpException(
              `Атрибут «${definition.name}» содержит некорректного участника`,
              HttpStatus.BAD_REQUEST
            );
          }
          ids.forEach(id => participantIds.add(id));
          normalized[attributeId] = ids;
          break;
        }
        case TaskAttributeType.Date: {
          if (typeof value !== 'string') {
            throw new HttpException(
              `Атрибут «${definition.name}» должен содержать дату`,
              HttpStatus.BAD_REQUEST
            );
          }
          const date = new Date(value);
          if (Number.isNaN(date.getTime())) {
            throw new HttpException(
              `Атрибут «${definition.name}» содержит некорректную дату`,
              HttpStatus.BAD_REQUEST
            );
          }
          normalized[attributeId] = date.toISOString();
          break;
        }
        case TaskAttributeType.Text:
          if (typeof value !== 'string' || value.length > 5000) {
            throw new HttpException(
              `Атрибут «${definition.name}» должен содержать текст до 5000 символов`,
              HttpStatus.BAD_REQUEST
            );
          }
          normalized[attributeId] = value;
          break;
        case TaskAttributeType.Number:
          if (typeof value !== 'number' || !Number.isFinite(value)) {
            throw new HttpException(
              `Атрибут «${definition.name}» должен содержать число`,
              HttpStatus.BAD_REQUEST
            );
          }
          normalized[attributeId] = value;
          break;
      }
    }

    if (participantIds.size) {
      await this.projectAccess.assertAssigneesBelongToProject(
        projectId,
        [...participantIds],
        transaction
      );
    }

    return normalized;
  }

  /** Один набор чтений обслуживает все канонические проверки задач запроса ERP. */
  private async loadTaskAccessContext(
    taskIds: number[],
    userId: number,
    transaction: Transaction
  ): Promise<TaskAccessContext> {
    const tasks = await this.taskRepository.findAll({
      attributes: [
        'id',
        'columnId',
        'createdById',
        'controllerIds',
        'responsibleIds',
        'startDate'
      ],
      where: { id: { [Op.in]: taskIds } },
      order: [['id', 'ASC']],
      transaction
    });
    const columnIds = [...new Set(tasks.map(task => task.columnId))];
    const columns = columnIds.length
      ? await this.columnRepository.findAll({
          attributes: ['id', 'boardId'],
          where: { id: { [Op.in]: columnIds } },
          order: [['id', 'ASC']],
          transaction
        })
      : [];
    const boardIds = [...new Set(columns.map(column => column.boardId))];
    const boards = boardIds.length
      ? await this.boardRepository.findAll({
          attributes: ['id', 'projectId'],
          where: { id: { [Op.in]: boardIds } },
          order: [['id', 'ASC']],
          transaction
        })
      : [];
    const projectAccess = await this.projectAccess.loadReadAccess(
      [...new Set(boards.map(board => board.projectId))],
      userId,
      transaction
    );

    return {
      tasksById: new Map(tasks.map(task => [task.id, task])),
      columnsById: new Map(columns.map(column => [column.id, column])),
      boardsById: new Map(boards.map(board => [board.id, board])),
      projectAccess
    };
  }

  private async getColumnLocation(
    columnId: number,
    transaction?: Transaction,
    includeArchived = false,
    context?: TaskAccessContext
  ): Promise<TaskColumnLocation> {
    const column = context
      ? context.columnsById.get(columnId)
      : await this.columnRepository.findByPk(columnId, {
          transaction
        });
    if (!column) {
      throw new HttpException('Колонка не найдена', HttpStatus.NOT_FOUND);
    }

    const board = context
      ? context.boardsById.get(column.boardId)
      : await this.boardRepository.findByPk(column.boardId, {
          transaction,
          ...(includeArchived ? { paranoid: false } : {})
        });
    if (!board) {
      throw new HttpException('Доска не найдена', HttpStatus.NOT_FOUND);
    }

    return { column, board, projectId: board.projectId };
  }

  private async assertColumnAccess(
    columnId: number,
    userId: number,
    transaction?: Transaction,
    includeArchived = false,
    context?: TaskAccessContext
  ): Promise<TaskColumnLocation> {
    const location = await this.getColumnLocation(
      columnId,
      transaction,
      includeArchived,
      context
    );
    await this.projectAccess.assertCanRead(
      location.projectId,
      userId,
      transaction,
      context?.projectAccess
    );
    return location;
  }

  private async assertTaskAccess(
    taskId: number,
    userId: number,
    transaction?: Transaction,
    lockForUpdate = false,
    includeArchived = false,
    context?: TaskAccessContext
  ): Promise<Task> {
    const task = context
      ? context.tasksById.get(taskId)
      : await this.taskRepository.findByPk(taskId, {
          transaction,
          ...(includeArchived ? { paranoid: false } : {}),
          ...(transaction && lockForUpdate
            ? { lock: transaction.LOCK.UPDATE }
            : {})
        });
    if (!task) {
      throw new HttpException('Задача не найдена', HttpStatus.NOT_FOUND);
    }
    await this.assertColumnAccess(
      task.columnId,
      userId,
      transaction,
      includeArchived,
      context
    );
    return task;
  }

  private normalizeIds(ids: number[] = []): number[] {
    return [...new Set(ids.map(Number))].sort((left, right) => left - right);
  }

  private normalizeDate(
    value: Date | string | null | undefined
  ): string | null {
    if (!value) return null;
    const date = value instanceof Date ? value : new Date(value);
    return Number.isNaN(date.getTime()) ? String(value) : date.toISOString();
  }

  /** Не допускает обратный диапазон, сохраняя совместимость с незаполненными старыми сроками. */
  private assertTaskDateOrder(
    startDate: Date | string | null | undefined,
    dueDate: Date | string | null | undefined
  ): void {
    if (!startDate || !dueDate) return;

    const start = startDate instanceof Date ? startDate : new Date(startDate);
    const due = dueDate instanceof Date ? dueDate : new Date(dueDate);

    if (due.getTime() < start.getTime()) {
      throw new HttpException(
        'Требуемое время готовности не может быть раньше даты начала работ',
        HttpStatus.BAD_REQUEST
      );
    }
  }

  /**
   * Атомарно выделяет последовательный диапазон номеров задач проекта.
   */
  private async allocateTaskNumbers(
    projectId: number,
    count: number,
    transaction: Transaction
  ): Promise<number> {
    // Блокировка проекта сериализует все конкурентные операции нумерации.
    const project = await this.projectRepository.findByPk(projectId, {
      transaction,
      lock: transaction.LOCK.UPDATE
    });
    if (!project) {
      throw new HttpException('Проект не найден', HttpStatus.NOT_FOUND);
    }

    // Реальный максимум страхует проекты с устаревшим taskCounter.
    const [maximum] = await this.sequelize.query<{
      maxTaskNumber: number | string;
    }>(
      `SELECT COALESCE(MAX(task.task_number), 0)::int AS "maxTaskNumber"
       FROM tasks task
       INNER JOIN board_columns column_item
         ON column_item.id = task.column_id
       INNER JOIN boards board
         ON board.id = column_item.board_id
       WHERE board.project_id = :projectId`,
      {
        replacements: { projectId },
        transaction,
        type: QueryTypes.SELECT
      }
    );

    const currentMaximum = Math.max(
      Number(project.taskCounter) || 0,
      Number(maximum?.maxTaskNumber) || 0
    );
    const firstTaskNumber = currentMaximum + 1;

    project.taskCounter = currentMaximum + count;
    await project.save({ transaction });

    return firstTaskNumber;
  }

  /**
   * Нормализует пустое HTML-описание для сравнения в истории действий.
   */
  private normalizeDescription(value: string | null | undefined): string {
    // Tiptap может представить пустой редактор как пустую строку или пустой p.
    const description = value?.trim() || '';
    if (!description) {
      return '';
    }

    // Убираем только безопасную пустую обёртку, сохраняя значимые HTML-элементы.
    const content = description
      .replace(/&(?:nbsp|#160|#xA0);/gi, '')
      .replace(/<br\s*\/?>/gi, '')
      .replace(/<\/?(?:p|div)(?:\s[^>]*)?>/gi, '')
      .trim();

    return content ? description : '';
  }

  private async getAssigneeIds(
    taskId: number,
    transaction: Transaction
  ): Promise<number[]> {
    const assignees = await this.assigneeRepository.findAll({
      where: { taskId },
      attributes: ['userId'],
      transaction
    });
    return this.normalizeIds(assignees.map(assignee => assignee.userId));
  }

  private async getTagIds(
    taskId: number,
    transaction: Transaction
  ): Promise<number[]> {
    const tags = await this.taskTagRepository.findAll({
      where: { taskId },
      attributes: ['projectTagId'],
      transaction
    });
    return this.normalizeIds(tags.map(tag => tag.projectTagId));
  }

  private createdTaskChanges(
    task: Task,
    assigneeIds: number[] = [],
    tagIds: number[] = []
  ) {
    return this.activityEvents.buildChanges({
      controllerIds: { before: [], after: task.controllerIds },
      responsibleIds: { before: [], after: task.responsibleIds },
      timeNormMinutes: { before: null, after: task.timeNormMinutes },
      title: { before: null, after: task.title },
      linkedEntity: { before: null, after: task.linkedEntity },
      description: { before: null, after: task.description },
      priority: { before: null, after: task.priority },
      approvalStatus: { before: null, after: task.approvalStatus },
      dueDate: { before: null, after: this.normalizeDate(task.dueDate) },
      startDate: { before: null, after: this.normalizeDate(task.startDate) },
      customAttributeValues: {
        before: null,
        after: task.customAttributeValues
      },
      columnId: { before: null, after: task.columnId },
      parentTaskId: { before: null, after: task.parentTaskId },
      assigneeIds: { before: [], after: this.normalizeIds(assigneeIds) },
      tagIds: { before: [], after: this.normalizeIds(tagIds) }
    });
  }

  /** Отделяет архивные записи от активных до поиска и пагинации. */
  private archiveTaskOptions(
    archive?: 'active' | 'archived',
    archivedBoard = false
  ): Pick<FindOptions<Task>, 'where' | 'paranoid'> {
    // У старых архивных досок задачи могли остаться без собственной метки архива.
    if (archivedBoard) return { paranoid: false };

    return archive === 'archived'
      ? { paranoid: false, where: { deletedAt: { [Op.ne]: null } } }
      : {};
  }

  /** Общие связи сохраняются и у архивных задач; сам архив не удаляет файлы или участников. */
  private taskIncludes(
    archive?: 'active' | 'archived',
    archivedBoard = false
  ): IncludeOptions[] {
    return [
      {
        model: TaskAssignee,
        as: 'assignees',
        separate: true,
        include: [
          {
            model: User,
            as: 'user',
            attributes: ['id', 'login', 'initial', 'image']
          }
        ]
      },
      {
        model: TaskTag,
        as: 'tags',
        separate: true,
        include: [
          {
            model: ProjectTag,
            as: 'projectTag',
            attributes: ['id', 'label', 'color', 'description']
          }
        ]
      },
      {
        model: TaskAttachment,
        as: 'attachments',
        separate: true,
        attributes: ['id', 'fileName', 'objectName', 'mimeType', 'size']
      },
      {
        model: Task,
        as: 'subtasks',
        ...this.archiveTaskOptions(archive, archivedBoard),
        separate: true,
        attributes: [
          'id',
          'createdById',
          'controllerIds',
          'responsibleIds',
          'timeNormMinutes',
          'taskNumber',
          'title',
          'description',
          'priority',
          'approvalStatus',
          'dueDate',
          'startDate',
          'customAttributeValues',
          'linkedEntity',
          'parentTaskId',
          'columnId',
          'order',
          'deletedAt',
          'updatedAt'
        ],
        include: [
          {
            model: TaskAssignee,
            as: 'assignees',
            separate: true,
            include: [
              {
                model: User,
                as: 'user',
                attributes: ['id', 'login', 'initial']
              }
            ]
          },
          {
            model: TaskTag,
            as: 'tags',
            separate: true,
            include: [
              {
                model: ProjectTag,
                as: 'projectTag',
                attributes: ['id', 'label', 'color']
              }
            ]
          }
        ]
      }
    ];
  }

  /** Та же проверка владельца/участника, что ProjectAccessService.assertCanRead. */
  private taskProjectReaderAccess(): string {
    return `(project.created_by_id = :userId OR EXISTS (
      SELECT 1 FROM project_members member
      WHERE member.project_id = project.id AND member.user_id = :userId
    ))`;
  }

  /** Выбранные колонки определяют работу в ПЗ. Без выбора действует статус доски. */
  private productionInProgress(
    defaultCondition = "col.status IS NOT DISTINCT FROM 'in_progress'"
  ): string {
    return `(CASE WHEN project.show_in_production AND cardinality(project.production_in_progress_column_ids) > 0
      THEN col.id = ANY(project.production_in_progress_column_ids)
      ELSE ${defaultCondition} END)`;
  }

  /** Общие назначения и архивы; планирование не ограничивается проектами читателя. */
  private personalTaskSource(
    query: PersonalTaskQueryDto,
    hasExecutor = false,
    allExecutors = false
  ): string {
    // В ERP и Board разные PK: сопоставляем только подтверждённый erp_id.
    const executorSource = allExecutors
      ? `JOIN task_assignees workload_assignment ON workload_assignment.task_id = task.id
         JOIN users executor ON executor.id = workload_assignment.user_id
           AND executor.ban = false
           AND CASE WHEN executor.erp_id ~ '^[1-9][0-9]{0,9}$'
             THEN executor.erp_id::bigint <= 2147483647 ELSE false END`
      : hasExecutor
        ? `JOIN users executor ON executor.erp_id IN (:executorErpIds) AND executor.ban = false`
        : '';
    const assignedUser = hasExecutor ? 'executor.id' : ':userId';
    const statusFilter = query.columnStatuses?.length
      ? ' AND col.status IN (:columnStatuses)'
      : query.columnStatus
        ? ' AND col.status = :columnStatus'
        : '';
    const columnFilter = query.columnIds?.length
      ? ' AND col.id IN (:columnIds)'
      : query.columnId
        ? ' AND col.id = :columnId'
        : '';
    const nameFilter = query.search?.trim()
      ? ' AND strpos(lower(task.title), lower(:search)) > 0'
      : '';

    // Назначение разрешено участнику проекта независимо от состава конкретной доски.
    // Иначе созданная штатным API задача исчезает из загрузки и списка ПЗ исполнителя.
    return `FROM tasks task
       JOIN board_columns col ON col.id = task.column_id AND col."deletedAt" IS NULL
       JOIN boards board ON board.id = col.board_id AND board."deletedAt" IS NULL
       JOIN projects project ON project.id = board.project_id AND project."deletedAt" IS NULL
       ${executorSource}
       ${
         hasExecutor
           ? `LEFT JOIN LATERAL (
         SELECT MAX(personal.production_start_date) AS start_date FROM task_assignees personal
         WHERE personal.task_id = task.id AND personal.user_id = executor.id
       ) production_planning ON true`
           : ''
       }
       WHERE task."deletedAt" IS NULL
         ${hasExecutor ? '' : `AND ${this.taskProjectReaderAccess()}`}
         ${
           hasExecutor
             ? `AND EXISTS (SELECT 1 FROM project_members executor_member
                  WHERE executor_member.project_id = project.id
                    AND executor_member.user_id = executor.id)`
             : ''
         }
         AND ${
           query.scope === 'assigned'
             ? `EXISTS (SELECT 1 FROM task_assignees assignment
                 WHERE assignment.task_id = task.id AND assignment.user_id = ${assignedUser})`
             : 'task.created_by_id = :userId'
         }${statusFilter}${columnFilter}${nameFilter}`;
  }

  /** Возвращает факты загрузки всех проектов после проверки права планирования в guard. */
  async getExecutorWorkload(
    userId: number,
    query: ExecutorWorkloadQueryDto
  ): Promise<ExecutorWorkloadTask[]> {
    const start = new Date(query.start).getTime();
    const end = new Date(query.end).getTime();
    const debtBefore = query.debtBefore
      ? new Date(query.debtBefore).getTime()
      : null;

    // Ограничиваем выборку периодом; полночь следующего дня не входит в текущую страницу.
    if (
      !Number.isFinite(start) ||
      !Number.isFinite(end) ||
      end <= start ||
      end - start > 31 * 86400000 ||
      (debtBefore !== null &&
        (!Number.isFinite(debtBefore) || debtBefore > start))
    ) {
      throw new HttpException(
        'Конец периода должен быть позже начала',
        HttpStatus.BAD_REQUEST
      );
    }

    const executorErpIds = [...new Set(query.erpUserIds ?? [])].map(String);
    const activeColumn =
      "(col.status IS NULL OR col.status NOT IN ('completed', 'in_review', 'archived'))";
    const workloadColumn = query.onlyProductionProjects
      ? `project.show_in_production AND ${this.productionInProgress(activeColumn)}`
      : activeColumn;

    // EXISTS в общей выборке не удваивает норму при повторном назначении.
    // Отбираем начало ИЛИ готовность: клиент относит полную норму к каждому дню.
    return this.sequelize.query<ExecutorWorkloadTask>(
      `SELECT executor.erp_id::int AS "executorId", task.id AS "taskId",
         project.id AS "projectId", project.title AS "projectName",
         COALESCE(production_planning.start_date, task.start_date) AS "startDate", task.due_date AS "dueDate",
         task.time_norm_minutes AS "timeNormMinutes",
         COALESCE(COALESCE(production_planning.start_date, task.start_date) < :debtBefore, false) AS "isDebt"
       ${this.personalTaskSource({ scope: 'assigned' }, true, !query.erpUserIds)}
         AND ${workloadColumn}
         AND ((COALESCE(production_planning.start_date, task.start_date) >= :start AND COALESCE(production_planning.start_date, task.start_date) < :end)
           OR (task.due_date >= :start AND task.due_date < :end)
           OR COALESCE(production_planning.start_date, task.start_date) < :debtBefore)
         AND (task.time_norm_minutes > 0 OR COALESCE(production_planning.start_date, task.start_date) < :debtBefore)
       ORDER BY task.id, executor.erp_id::int`,
      {
        replacements: {
          userId,
          executorErpIds,
          start: new Date(start),
          end: new Date(end),
          debtBefore: debtBefore === null ? null : new Date(debtBefore)
        },
        type: QueryTypes.SELECT
      }
    );
  }

  /** Счётчик раздела учитывает все его задачи, а не только первую видимую страницу. */
  async getPersonalTaskIds(
    userId: number,
    query: PersonalTaskQueryDto
  ): Promise<number[]> {
    const records = await this.sequelize.query<{ id: number }>(
      `SELECT task.id ${this.personalTaskSource(query)} ORDER BY task.id`,
      {
        replacements: {
          userId,
          columnStatus: query.columnStatus,
          columnStatuses: query.columnStatuses,
          columnId: query.columnId,
          columnIds: query.columnIds,
          search: query.search?.trim()
        },
        type: QueryTypes.SELECT
      }
    );

    return records.map(record => record.id);
  }

  /** Проверка доступа к счётчику не загружает описание и граф дочерних задач. */
  async assertCanReadTaskComments(
    taskId: number,
    userId: number
  ): Promise<void> {
    await this.assertTaskAccess(taskId, userId, undefined, false, true);
  }

  /** Личный список сохраняет доступ проекта; планирование возвращает его отдельным признаком. */
  async getPersonalTasks(
    userId: number,
    query: PersonalTaskQueryDto = {},
    executorErpId?: string
  ): Promise<PersonalTaskPage> {
    const limit = query.limit ?? 50;
    const offset = query.offset ?? 0;
    const dateColumn =
      query.sortBy === 'startDate' ? 'task.start_date' : 'task.due_date';
    const direction = query.sortDirection === 'desc' ? 'DESC' : 'ASC';
    // Владелец или участник активного проекта: те же правила, что assertCanRead.
    // EXISTS не размножает задачу при нескольких участниках/назначениях.
    // Счётчики детей агрегируются только для выбранной страницы, без N+1 запросов.
    // Личный фильтр не скрывает дочерние задачи, архив и доступ остаются прежними.
    const [locations, columnOptions] = await Promise.all([
      this.sequelize.query<PersonalTaskLocation>(
        `WITH page AS MATERIALIZED (
         SELECT task.id, task.parent_task_id AS "parentTaskId",
           project.id AS "projectId", project.prefix AS "projectPrefix",
           project.attributes_owner_only AS "attributesOwnerOnly",
           ${executorErpId ? `${this.productionInProgress()} AS "isProductionInProgress",` : ''}
           ${executorErpId ? `CASE WHEN ${this.taskProjectReaderAccess()} THEN project.task_permissions ELSE NULL END AS "taskPermissions",` : ''}
           col.status AS "columnStatus", ${dateColumn} AS "sortDate", COUNT(*) OVER()::int AS total,
           ${this.taskProjectReaderAccess()} AS "canReadTask"
           ${
             executorErpId
               ? `, jsonb_build_object(
             'projectTitle', project.title, 'boardId', board.id,
             'boardTitle', board.title, 'columnTitle', col.title,
             'taskAttributeDefinitions', project.task_attribute_definitions
           ) AS "displayContext"`
               : ''
           }
         ${this.personalTaskSource(query, !!executorErpId)}
         ORDER BY ${dateColumn} ${direction} NULLS LAST, task.id ASC
         LIMIT :limit OFFSET :offset
       ), subtask_counts AS (
         SELECT child.parent_task_id AS "taskId", COUNT(*)::int AS total,
           COUNT(*) FILTER (WHERE child_col.status = :completedStatus)::int AS completed
         FROM tasks child
         JOIN page parent ON parent.id = child.parent_task_id AND parent."parentTaskId" IS NULL
         JOIN board_columns child_col ON child_col.id = child.column_id AND child_col."deletedAt" IS NULL
         JOIN boards child_board ON child_board.id = child_col.board_id AND child_board."deletedAt" IS NULL
         JOIN projects child_project ON child_project.id = child_board.project_id AND child_project."deletedAt" IS NULL
         WHERE child."deletedAt" IS NULL
           AND (child_project.created_by_id = :userId OR EXISTS (
             SELECT 1 FROM project_members member
             WHERE member.project_id = child_project.id AND member.user_id = :userId
           ))
         GROUP BY child.parent_task_id
       )
       SELECT page.*, COALESCE(subtask_counts.total, 0) AS "subtasksTotal",
         COALESCE(subtask_counts.completed, 0) AS "subtasksCompleted"
       FROM page LEFT JOIN subtask_counts ON subtask_counts."taskId" = page.id
       ORDER BY page."sortDate" ${direction} NULLS LAST, page.id ASC`,
        {
          replacements: {
            userId,
            completedStatus: ColumnStatus.Completed,
            executorErpIds: executorErpId ? [executorErpId] : [],
            columnStatus: query.columnStatus,
            columnStatuses: query.columnStatuses,
            columnId: query.columnId,
            columnIds: query.columnIds,
            search: query.search?.trim(),
            limit: limit + 1,
            offset
          },
          type: QueryTypes.SELECT
        }
      ),
      // Варианты подчиняются доступу и разделу, но не зависят от выбранных фильтров.
      offset === 0 && !executorErpId && query.includeColumnOptions === 'true'
        ? this.sequelize.query<PersonalTaskColumnOption>(
            `SELECT DISTINCT col.id, col.title,
               board.title AS "boardTitle", project.title AS "projectTitle"
             ${this.personalTaskSource({ scope: query.scope })}
             ORDER BY "projectTitle", "boardTitle", col.title, col.id`,
            { replacements: { userId }, type: QueryTypes.SELECT }
          )
        : Promise.resolve(undefined)
    ]);
    const page = locations.slice(0, limit);
    if (!page.length) {
      // Смещение за концом списка не превращает его общее число в ноль.
      const [count] =
        offset > 0
          ? await this.sequelize.query<{ total: number }>(
              `SELECT COUNT(*)::int AS total ${this.personalTaskSource(query, !!executorErpId)}`,
              {
                replacements: {
                  userId,
                  executorErpIds: executorErpId ? [executorErpId] : [],
                  columnStatus: query.columnStatus,
                  columnStatuses: query.columnStatuses,
                  columnId: query.columnId,
                  columnIds: query.columnIds,
                  search: query.search?.trim()
                },
                type: QueryTypes.SELECT
              }
            )
          : [];

      return {
        items: [],
        total: count?.total ?? 0,
        offset,
        hasMore: false,
        ...(columnOptions ? { columnOptions } : {})
      };
    }

    // Не загружаем файлы и дочерние карточки; описание нужно только таблице ПЗ.
    const tasks = await this.taskRepository.findAll({
      attributes: [
        'id',
        'taskNumber',
        'title',
        // ПЗ показывает описание задачи; прежний личный список остаётся лёгким.
        ...(executorErpId
          ? ['description', 'linkedEntity', 'customAttributeValues']
          : []),
        'createdById',
        'controllerIds',
        'responsibleIds',
        'timeNormMinutes',
        'priority',
        'approvalStatus',
        'startDate',
        'dueDate',
        'columnId',
        'parentTaskId',
        'order',
        'createdAt',
        'updatedAt'
      ],
      where: { id: { [Op.in]: page.map(item => item.id) } },
      include: this.taskIncludes().filter(
        include => include.as === 'assignees' || include.as === 'tags'
      )
    });
    const byId = new Map(tasks.map(task => [task.id, task]));
    // Подписи контроллеров/ответственных берём одним пакетом только для этих задач.
    const participantIds = executorErpId
      ? [
          ...new Set(
            tasks.flatMap(task => [
              ...(task.controllerIds ?? [task.createdById]),
              ...(task.responsibleIds ?? []),
              ...task.assignees.map(assignment => assignment.userId),
              ...Object.values(task.customAttributeValues ?? {}).flatMap(
                value => (Array.isArray(value) ? value.map(Number) : [])
              )
            ])
          )
        ].filter(id => Number.isSafeInteger(id) && id > 0)
      : [];
    const parentIds = executorErpId
      ? tasks.flatMap(task => (task.parentTaskId ? [task.parentTaskId] : []))
      : [];
    const [participants, parents] = await Promise.all([
      participantIds.length
        ? User.findAll({
            attributes: ['id', 'login', 'initial', 'image'],
            where: { id: { [Op.in]: participantIds } }
          })
        : Promise.resolve([]),
      parentIds.length
        ? this.taskRepository.findAll({
            attributes: ['id', 'title', 'taskNumber', 'parentTaskId'],
            where: { id: { [Op.in]: parentIds } }
          })
        : Promise.resolve([])
    ]);
    const items = page.flatMap(location => {
      const task = byId.get(location.id);

      return task
        ? [
            {
              task,
              projectId: location.projectId,
              projectPrefix: location.projectPrefix,
              columnStatus: location.columnStatus,
              subtaskCounter: {
                total: location.subtasksTotal,
                completed: location.subtasksCompleted
              },
              ...(executorErpId
                ? {
                    attributesOwnerOnly: location.attributesOwnerOnly,
                    isProductionInProgress: location.isProductionInProgress,
                    ...(location.canReadTask
                      ? {
                          taskPermissions: getTaskPermissionsForBoard(
                            location.taskPermissions,
                            location.displayContext?.boardId
                          )
                        }
                      : {}),
                    canReadTask: location.canReadTask,
                    ...(location.displayContext
                      ? {
                          displayContext: {
                            ...location.displayContext,
                            users: participants.filter(
                              user =>
                                (
                                  task.controllerIds ?? [task.createdById]
                                ).includes(user.id) ||
                                task.responsibleIds?.includes(user.id) ||
                                task.assignees.some(
                                  assignment => assignment.userId === user.id
                                ) ||
                                Object.values(
                                  task.customAttributeValues ?? {}
                                ).some(
                                  value =>
                                    Array.isArray(value) &&
                                    value.some(id => Number(id) === user.id)
                                )
                            ),
                            parentTask: parents.find(
                              parent => parent.id === task.parentTaskId
                            )
                          }
                        }
                      : {})
                  }
                : {})
            }
          ]
        : [];
    });

    return {
      items,
      total: Number(locations[0].total),
      offset: offset + page.length,
      hasMore: locations.length > limit,
      ...(columnOptions ? { columnOptions } : {})
    };
  }

  /** Читает лёгкий снимок основных задач Ганта с теми же правами проекта и архивом. */
  async getProjectGantt(
    projectId: number,
    userId: number,
    query: TaskGanttQueryDto = {}
  ): Promise<TaskGanttSnapshot> {
    try {
      await this.projectAccess.assertCanRead(projectId, userId);
      const assigneeIds = [...new Set(query.assigneeIds ?? [])];
      // «Я» включает мои назначения и созданные мной задачи, делегированные другим.
      // ID создателя берётся из проверенной сессии, а не из параметров браузера.
      const includeCreatedBySelf = assigneeIds.includes(userId);
      const selectedTaskQuery = includeCreatedBySelf
        ? `SELECT DISTINCT assignment.task_id
          FROM task_assignees assignment
          JOIN tasks assigned_task ON assigned_task.id = assignment.task_id
          JOIN board_columns assigned_column ON assigned_column.id = assigned_task.column_id
          JOIN boards assigned_board ON assigned_board.id = assigned_column.board_id
          WHERE assigned_board.project_id = :projectId
            AND (
              assignment.user_id IN (:assigneeIds)
              OR (assigned_task.created_by_id = :userId AND assignment.user_id <> :userId)
            )`
        : `SELECT DISTINCT task_id FROM task_assignees
          WHERE user_id IN (:assigneeIds)`;
      const source = `
        FROM tasks task
        ${
          assigneeIds.length
            ? `JOIN (${selectedTaskQuery}) selected ON selected.task_id = task.id`
            : ''
        }
        JOIN board_columns col ON col.id = task.column_id AND col."deletedAt" IS NULL
        JOIN boards board ON board.id = col.board_id AND board."deletedAt" IS NULL
        WHERE board.project_id = :projectId
          AND task."deletedAt" IS NULL
          AND task.parent_task_id IS NULL`;
      const replacements = { projectId, assigneeIds, userId };

      if (query.summaryOnly === 'true') {
        const counts = await this.sequelize.query<{ total: string }>(
          `SELECT COUNT(*) AS total ${source}`,
          { replacements, type: QueryTypes.SELECT }
        );

        return { items: [], total: Number(counts[0].total) };
      }

      // Один упорядоченный запрос вместо загрузки полного графа задач каждой доски.
      // DISTINCT в выборе исполнителей не размножает строки при нескольких совпадениях.
      const tasks = await this.sequelize.query<
        Omit<TaskGanttItem, 'assignees'>
      >(
        `SELECT task.id, task.task_number AS "taskNumber", task.title, task.priority,
          task.start_date AS "startDate", task.due_date AS "dueDate",
          task.column_id AS "columnId", col.board_id AS "boardId",
          col.status AS "columnStatus", col.color AS "columnColor",
          task.created_by_id AS "createdById", task.controller_ids AS "controllerIds",
          task.responsible_ids AS "responsibleIds", task.time_norm_minutes AS "timeNormMinutes",
          task."order", task."updatedAt"
          ${source}
          ORDER BY board."order", board."createdAt", board.id, col."order", task."order", task.id`,
        { replacements, type: QueryTypes.SELECT }
      );

      // Читаем назначения одной порцией, без JOIN с пользователями и без запроса на каждую задачу.
      const assignments = tasks.length
        ? await this.assigneeRepository.findAll({
            attributes: ['taskId', 'userId'],
            where: { taskId: { [Op.in]: tasks.map(task => task.id) } },
            order: [['id', 'ASC']],
            raw: true
          })
        : [];
      const byTask = new Map<number, { userId: number }[]>();

      for (const assignment of assignments) {
        const values = byTask.get(assignment.taskId) ?? [];
        values.push({ userId: assignment.userId });
        byTask.set(assignment.taskId, values);
      }

      const items = tasks.map(task => ({
        ...task,
        assignees: byTask.get(task.id) ?? []
      }));

      return { items, total: items.length };
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('getProjectGantt failed', error);
      throw new HttpException(
        'Ошибка при получении задач',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /** Получить все задачи доски. */
  async getByBoard(boardId: number, userId: number): Promise<Task[]> {
    try {
      const board = await this.boardRepository.findByPk(boardId);
      if (!board) {
        throw new HttpException('Доска не найдена', HttpStatus.NOT_FOUND);
      }
      await this.projectAccess.assertCanRead(board.projectId, userId);
      const columns = await this.columnRepository.findAll({
        where: { boardId },
        attributes: ['id']
      });
      const columnIds = columns.map(c => c.id);

      return await this.taskRepository.findAll({
        where: { columnId: columnIds, parentTaskId: null },
        include: this.taskIncludes(),
        order: [['order', 'ASC']]
      });
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('getByBoard failed', error);
      throw new HttpException(
        'Ошибка при получении задач',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Получить все задачи колонки
   */
  async getByColumn(
    columnId: number,
    userId: number,
    query: TaskListQueryDto = {}
  ): Promise<Task[] | TaskListPage> {
    try {
      const location =
        query.archive === 'archived'
          ? await this.assertColumnAccess(columnId, userId, undefined, true)
          : await this.assertColumnAccess(columnId, userId);
      const archivedBoard = Boolean(location?.board?.deletedAt);
      this.validateTaskDateFilters(query);
      const archiveOptions = this.archiveTaskOptions(
        query.archive,
        archivedBoard
      );
      // Старые клиенты сохраняют группировку по корням; новый канбан запрашивает сами карточки.
      const flatSubtasks =
        query.archive === 'archived' ||
        Boolean(query.includeSubtasks && query.flatSubtasks);
      query = { ...query, flatSubtasks };
      const search = query.search?.trim();
      const searchRootTaskIds = search
        ? await this.findMatchingRootTaskIds(
            columnId,
            search,
            flatSubtasks,
            query.archive,
            archivedBoard
          )
        : null;
      const filteredRootTaskIds = this.hasStructuredTaskFilters(query)
        ? await this.findFilteredRootTaskIds(columnId, query, archivedBoard)
        : null;
      const rootTaskIds = this.intersectOptionalIdLists(
        searchRootTaskIds,
        filteredRootTaskIds
      );
      const where = {
        ...archiveOptions.where,
        columnId,
        ...(flatSubtasks ? {} : { parentTaskId: null }),
        ...(rootTaskIds !== null ? { id: { [Op.in]: rootTaskIds } } : {})
      };
      const isPaginated = query.limit !== undefined;
      const limit = query.limit ?? 0;
      const offset = query.offset ?? 0;

      if (!isPaginated) {
        return await this.taskRepository.findAll({
          ...archiveOptions,
          where,
          include: this.taskIncludes(query.archive, archivedBoard),
          order: [
            ['order', 'ASC'],
            ['id', 'ASC']
          ]
        });
      }

      const [total, items, rootTotal] = await Promise.all([
        this.taskRepository.count({ ...archiveOptions, where }),
        this.taskRepository.findAll({
          ...archiveOptions,
          where,
          include: this.taskIncludes(query.archive, archivedBoard),
          order: [
            ['order', 'ASC'],
            ['id', 'ASC']
          ],
          limit,
          offset
        }),
        flatSubtasks
          ? this.taskRepository.count({
              ...archiveOptions,
              where: { ...where, parentTaskId: null }
            })
          : Promise.resolve(undefined)
      ]);

      return {
        items,
        total,
        ...(flatSubtasks ? { rootTotal } : {}),
        limit,
        offset,
        hasMore: offset + items.length < total
      };
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('getByColumn failed', error);
      throw new HttpException(
        'Ошибка при получении задач колонки',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Находит корневые задачи, у которых совпал номер, текст самой задачи
   * или текст одной из подзадач.
   */
  private async findMatchingRootTaskIds(
    columnId: number,
    search: string,
    flatSubtasks = false,
    archive?: 'active' | 'archived',
    archivedBoard = false
  ): Promise<number[]> {
    const trailingNumber = search.match(/(\d+)$/)?.[1];
    const matches = await this.taskRepository.findAll({
      ...this.archiveTaskOptions(archive, archivedBoard),
      where: {
        ...this.archiveTaskOptions(archive, archivedBoard).where,
        columnId,
        [Op.or]: [
          { title: { [Op.iLike]: `%${search}%` } },
          { description: { [Op.iLike]: `%${search}%` } },
          ...(trailingNumber ? [{ taskNumber: Number(trailingNumber) }] : [])
        ]
      },
      attributes: ['id', 'parentTaskId'],
      raw: true
    });

    return [
      ...new Set(
        matches.map(task =>
          Number(flatSubtasks ? task.id : task.parentTaskId || task.id)
        )
      )
    ];
  }

  /** Проверяет, есть ли в запросе фильтры по атрибутам задачи. */
  private hasStructuredTaskFilters(query: TaskListQueryDto): boolean {
    return Boolean(
      query.assigneeIds?.length ||
      query.creatorIds?.length ||
      query.priorities?.length ||
      query.tagIds?.length ||
      query.startDateFrom ||
      query.startDateTo ||
      query.dueDateFrom ||
      query.dueDateTo
    );
  }

  /** Не допускает обратный период после проверки доступа к проекту. */
  private validateTaskDateFilters(query: TaskListQueryDto): void {
    for (const [from, to] of [
      [query.startDateFrom, query.startDateTo],
      [query.dueDateFrom, query.dueDateTo]
    ]) {
      if (from && to && Date.parse(from) > Date.parse(to)) {
        throw new HttpException(
          'Начало периода не может быть позже окончания',
          HttpStatus.BAD_REQUEST
        );
      }
    }
  }

  /** Сравнивает дату с включительными границами; пустая дата не совпадает с выбранным периодом. */
  private matchesTaskDateRange(
    date: Date | null | undefined,
    from?: string,
    to?: string
  ): boolean {
    if (!from && !to) return true;
    if (!date || Number.isNaN(date.getTime())) return false;

    const timestamp = date.getTime();

    return (
      (!from || timestamp >= Date.parse(from)) &&
      (!to || timestamp <= Date.parse(to))
    );
  }

  /** Пересекает два необязательных списка, не превращая отсутствие фильтра в пустой результат. */
  private intersectOptionalIdLists(
    left: number[] | null,
    right: number[] | null
  ): number[] | null {
    if (left === null) return right;
    if (right === null) return left;

    const rightIds = new Set(right);
    return left.filter(id => rightIds.has(id));
  }

  /** Пересекает идентификаторы задач, совпавших с разными группами фильтров. */
  private intersectTaskIdSets(
    current: Set<number>,
    next: Set<number>
  ): Set<number> {
    return new Set([...current].filter(id => next.has(id)));
  }

  /** Поднимается по цепочке родителей и возвращает ID корневой карточки. */
  private findRootTaskId(taskId: number, tasksById: Map<number, Task>): number {
    const visitedTaskIds = new Set<number>();
    let currentTaskId = taskId;

    while (!visitedTaskIds.has(currentTaskId)) {
      visitedTaskIds.add(currentTaskId);
      const parentTaskId = Number(
        tasksById.get(currentTaskId)?.parentTaskId || 0
      );

      if (!parentTaskId) return currentTaskId;
      currentTaskId = parentTaskId;
    }

    return taskId;
  }

  /**
   * Загружает корневые задачи запрошенной колонки и, при необходимости,
   * всех их потомков независимо от колонки внутри доски.
   */
  private async findFilterCandidates(
    columnId: number,
    query: TaskListQueryDto,
    archivedBoard = false
  ): Promise<Task[]> {
    const filterPrioritiesInDatabase = Boolean(
      (!query.includeSubtasks || query.flatSubtasks) && query.priorities?.length
    );
    const attributes = [
      'id',
      'parentTaskId',
      ...(query.creatorIds?.length ? ['createdById'] : []),
      ...(query.startDateFrom || query.startDateTo ? ['startDate'] : []),
      ...(query.dueDateFrom || query.dueDateTo ? ['dueDate'] : []),
      ...(query.includeSubtasks ? ['priority'] : [])
    ];
    const roots = await this.taskRepository.findAll({
      ...this.archiveTaskOptions(query.archive, archivedBoard),
      where: {
        ...this.archiveTaskOptions(query.archive, archivedBoard).where,
        columnId,
        ...(query.flatSubtasks ? {} : { parentTaskId: null }),
        ...(filterPrioritiesInDatabase
          ? { priority: { [Op.in]: query.priorities } }
          : {})
      },
      attributes,
      raw: true
    });

    if (query.flatSubtasks || !query.includeSubtasks || !roots.length)
      return roots;

    const candidates = [...roots];
    const visitedTaskIds = new Set(roots.map(task => Number(task.id)));
    let parentTaskIds = [...visitedTaskIds];

    while (parentTaskIds.length) {
      const children = await this.taskRepository.findAll({
        where: { parentTaskId: { [Op.in]: parentTaskIds } },
        attributes,
        raw: true
      });
      const newChildren = children.filter(
        task => !visitedTaskIds.has(Number(task.id))
      );

      if (!newChildren.length) break;

      candidates.push(...newChildren);
      newChildren.forEach(task => visitedTaskIds.add(Number(task.id)));
      parentTaskIds = newChildren.map(task => Number(task.id));
    }

    return candidates;
  }

  /**
   * Находит корневые карточки, внутри которых задача или разрешённая подзадача
   * одновременно совпала со всеми выбранными группами фильтров.
   */
  private async findFilteredRootTaskIds(
    columnId: number,
    query: TaskListQueryDto,
    archivedBoard = false
  ): Promise<number[]> {
    const candidates = await this.findFilterCandidates(
      columnId,
      query,
      archivedBoard
    );
    const candidatesById = new Map(
      candidates.map(task => [Number(task.id), task])
    );
    let matchingTaskIds = new Set(
      candidates
        .filter(
          task =>
            (!query.creatorIds?.length ||
              query.creatorIds.includes(Number(task.createdById))) &&
            (!query.includeSubtasks ||
              !query.priorities?.length ||
              query.priorities.includes(task.priority)) &&
            this.matchesTaskDateRange(
              task.startDate,
              query.startDateFrom,
              query.startDateTo
            ) &&
            this.matchesTaskDateRange(
              task.dueDate,
              query.dueDateFrom,
              query.dueDateTo
            )
        )
        .map(task => Number(task.id))
    );

    if (query.assigneeIds?.length && matchingTaskIds.size) {
      const assignments = await this.assigneeRepository.findAll({
        where: {
          taskId: { [Op.in]: [...matchingTaskIds] },
          userId: { [Op.in]: query.assigneeIds }
        },
        attributes: ['taskId'],
        raw: true
      });
      matchingTaskIds = this.intersectTaskIdSets(
        matchingTaskIds,
        new Set(assignments.map(assignment => Number(assignment.taskId)))
      );
    }

    if (query.tagIds?.length && matchingTaskIds.size) {
      const taskTags = await this.taskTagRepository.findAll({
        where: {
          taskId: { [Op.in]: [...matchingTaskIds] },
          projectTagId: { [Op.in]: query.tagIds }
        },
        attributes: ['taskId'],
        raw: true
      });
      matchingTaskIds = this.intersectTaskIdSets(
        matchingTaskIds,
        new Set(taskTags.map(taskTag => Number(taskTag.taskId)))
      );
    }

    // Подзадача остаётся в своей колонке, даже если родитель не загружен или отфильтрован.
    if (query.flatSubtasks) return [...matchingTaskIds];

    return [
      ...new Set(
        [...matchingTaskIds].map(taskId =>
          this.findRootTaskId(taskId, candidatesById)
        )
      )
    ];
  }

  /**
   * Получить задачу по ID
   */
  async getById(id: number, userId: number): Promise<Task> {
    try {
      const accessibleTask = await this.assertTaskAccess(
        id,
        userId,
        undefined,
        false,
        true
      );
      const location = await this.getColumnLocation(
        accessibleTask.columnId,
        undefined,
        true
      );
      const task = await this.taskRepository.findByPk(id, {
        paranoid: false,
        include: [
          ...this.taskIncludes(
            accessibleTask.deletedAt ? 'archived' : 'active',
            Boolean(location.board.deletedAt)
          ),
          {
            model: BoardColumn,
            as: 'column',
            attributes: ['id', 'boardId']
          }
        ]
      });
      if (!task) {
        throw new HttpException('Задача не найдена', HttpStatus.NOT_FOUND);
      }
      return task;
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('getById failed', error);
      throw new HttpException(
        'Ошибка при получении задачи',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  async getHistory(id: number, userId: number, query: ActivityHistoryQueryDto) {
    const task = await this.assertTaskAccess(
      id,
      userId,
      undefined,
      false,
      true
    );
    const { projectId } = await this.getColumnLocation(
      task.columnId,
      undefined,
      true
    );

    return this.activityEvents.findByEntity({
      projectId,
      entityType: ActivityEntityType.Task,
      entityId: String(id),
      limit: query.limit,
      beforeId: query.beforeId
    });
  }

  /** Приводит строку SQL к контракту API учёта времени. */
  private mapTaskTimeEntry(record: TaskTimeEntryRecord): TaskTimeEntry {
    return {
      id: Number(record.id),
      createdById: Number(record.createdById),
      taskId: record.taskId === null ? null : Number(record.taskId),
      userId: Number(record.userId),
      durationMinutes: Number(record.durationMinutes),
      comment: record.comment,
      createdAt: record.createdAt,
      actor: {
        id: Number(record.actorId),
        image: record.actorImage,
        initial: record.actorInitial,
        login: record.actorLogin
      }
    };
  }

  /** Ограничивает объём всех отчётов времени одним и тем же периодом. */
  private assertTimeReportPeriod(query: TaskTimeReportQueryDto): void {
    const span = Date.parse(query.end) - Date.parse(query.start);

    if (!Number.isFinite(span) || span <= 0 || span > 32 * 86400000) {
      throw new HttpException(
        'Выберите период не более 32 дней',
        HttpStatus.BAD_REQUEST
      );
    }
  }

  /** Читает только самостоятельные записи; права раздела проверяет guard. */
  async getStandaloneTimeReport(
    query: TaskTimeReportQueryDto
  ): Promise<StandaloneTimeReportPage> {
    this.assertTimeReportPeriod(query);
    const limit = Math.min(Math.max(query.limit ?? 500, 1), 500);
    const records = await this.sequelize.query<
      TaskTimeEntryRecord &
        Pick<StandaloneTimeReportEntry, 'erpUserId' | 'serviceNumber'>
    >(
      `SELECT entry.id, entry.task_id AS "taskId", entry.user_id AS "userId",
        entry.created_by_id AS "createdById", entry.duration_minutes AS "durationMinutes",
        entry.comment, entry."createdAt", actor.id AS "actorId", actor.login AS "actorLogin",
        actor.initial AS "actorInitial", actor.image AS "actorImage",
        actor.erp_id AS "erpUserId", actor.service_number AS "serviceNumber"
       FROM task_time_entries entry JOIN users actor ON actor.id = entry.user_id
       WHERE entry.task_id IS NULL AND entry."createdAt" >= :start AND entry."createdAt" < :end
         ${query.beforeId ? 'AND entry.id < :beforeId' : ''}
       ORDER BY entry.id DESC LIMIT :limit`,
      {
        replacements: {
          start: new Date(query.start),
          end: new Date(query.end),
          beforeId: query.beforeId,
          limit: limit + 1
        },
        type: QueryTypes.SELECT
      }
    );
    const page = records.slice(0, limit);

    return {
      items: page.map(record => ({
        ...this.mapTaskTimeEntry(record),
        erpUserId: record.erpUserId,
        serviceNumber: record.serviceNumber
      })),
      nextCursor:
        records.length > limit ? Number(page[page.length - 1].id) : null
    };
  }

  /** Читает период без загрузки каждой задачи; доступ и авторство остаются прежними. */
  async getTimeReport(
    userId: number,
    query: TaskTimeReportQueryDto
  ): Promise<TaskTimeReportPage> {
    const start = new Date(query.start);
    const end = new Date(query.end);

    this.assertTimeReportPeriod(query);

    const projectIds = await this.projectAccess.getReadableProjectIds(userId);
    if (!projectIds.length) return { items: [], nextCursor: null };

    const limit = Math.min(Math.max(query.limit ?? 500, 1), 500);
    const records = await this.sequelize.query<
      TaskTimeEntryRecord & Omit<TaskTimeReportEntry, keyof TaskTimeEntry>
    >(
      `WITH report_entries AS (
       SELECT entry.id, entry.task_id AS "taskId", entry.user_id AS "userId",
        entry.created_by_id AS "createdById",
        entry.duration_minutes AS "durationMinutes", entry.comment, entry."createdAt",
        actor.id AS "actorId", actor.login AS "actorLogin", actor.initial AS "actorInitial",
        actor.image AS "actorImage", actor.erp_id AS "erpUserId", actor.service_number AS "serviceNumber",
        task.title AS "taskTitle", task.task_number AS "taskNumber",
        task.time_norm_minutes AS "timeNormMinutes", col.status AS "columnStatus",
        project.id AS "projectId", project.title AS "projectTitle", project.prefix AS "projectPrefix"
       FROM task_time_entries entry
       JOIN users actor ON actor.id = entry.user_id
       JOIN tasks task ON task.id = entry.task_id
       JOIN board_columns col ON col.id = task.column_id
       JOIN boards board ON board.id = col.board_id
       JOIN projects project ON project.id = board.project_id AND project."deletedAt" IS NULL
       WHERE project.id IN (:projectIds)
         AND entry."createdAt" >= :start AND entry."createdAt" < :end
         ${query.beforeId ? 'AND entry.id < :beforeId' : ''}
       ORDER BY entry.id DESC LIMIT :limit
       ), task_totals AS (
         SELECT history.task_id, SUM(history.duration_minutes)::double precision AS "taskTotalMinutes"
         FROM task_time_entries history
         JOIN (SELECT DISTINCT "taskId" FROM report_entries) selected ON selected."taskId" = history.task_id
         GROUP BY history.task_id
       )
       SELECT report_entries.*, task_totals."taskTotalMinutes"
       FROM report_entries JOIN task_totals ON task_totals.task_id = report_entries."taskId"
       ORDER BY report_entries.id DESC`,
      {
        replacements: {
          projectIds,
          start,
          end,
          beforeId: query.beforeId,
          limit: limit + 1
        },
        type: QueryTypes.SELECT
      }
    );
    const page = records.slice(0, limit);

    return {
      items: page.map(record => ({
        ...this.mapTaskTimeEntry(record),
        taskId: Number(record.taskId),
        erpUserId: record.erpUserId,
        serviceNumber: record.serviceNumber,
        taskTitle: record.taskTitle,
        taskNumber: Number(record.taskNumber),
        projectId: Number(record.projectId),
        projectTitle: record.projectTitle,
        projectPrefix: record.projectPrefix,
        timeNormMinutes: record.timeNormMinutes,
        columnStatus: normalizeLegacyColumnStatus(record.columnStatus),
        // Полное время не ограничивается месяцем: норма делится между всеми записями задачи.
        taskTotalMinutes: Number(record.taskTotalMinutes)
      })),
      nextCursor:
        records.length > limit ? Number(page[page.length - 1].id) : null
    };
  }

  /** Возвращает страницу записей и общее фактическое время задачи. */
  async getTimeEntries(
    id: number,
    userId: number,
    query: ActivityHistoryQueryDto
  ): Promise<TaskTimeEntryPage> {
    await this.assertTaskAccess(id, userId, undefined, false, true);
    const pageSize = Math.min(Math.max(query.limit || 50, 1), 100);
    // Итог и страницу читаем из одного снимка. Курсор ограничивает только записи.
    const records = await this.sequelize.query<TaskTimeEntryPageRecord>(
      `
        SELECT page.*, totals."totalMinutes"
        FROM (
          SELECT COALESCE(SUM(duration_minutes), 0)::double precision AS "totalMinutes"
          FROM task_time_entries
          WHERE task_id = :taskId
        ) totals
        LEFT JOIN LATERAL (
          SELECT
            entry.id,
            entry.task_id AS "taskId",
            entry.user_id AS "userId",
            entry.created_by_id AS "createdById",
            entry.duration_minutes AS "durationMinutes",
            entry.comment,
            entry."createdAt",
            actor.id AS "actorId",
            actor.login AS "actorLogin",
            actor.initial AS "actorInitial",
            actor.image AS "actorImage"
          FROM task_time_entries entry
          INNER JOIN users actor ON actor.id = entry.user_id
          WHERE entry.task_id = :taskId
            ${query.beforeId ? 'AND entry.id < :beforeId' : ''}
          ORDER BY entry.id DESC
          LIMIT :limit
        ) page ON TRUE
        ORDER BY page.id DESC
      `,
      {
        replacements: {
          taskId: id,
          beforeId: query.beforeId,
          limit: pageSize + 1
        },
        type: QueryTypes.SELECT
      }
    );
    const entries = records.filter(
      (record): record is TaskTimeEntryRecord & { totalMinutes: number } =>
        record.id !== null
    );
    const hasNextPage = entries.length > pageSize;
    const pageRecords = entries.slice(0, pageSize);

    return {
      items: pageRecords.map(record => this.mapTaskTimeEntry(record)),
      nextCursor: hasNextPage
        ? Number(pageRecords[pageRecords.length - 1].id)
        : null,
      totalMinutes: records[0].totalMinutes
    };
  }

  /** Учитывает время сотруднику, отдельно сохраняя пользователя, внёсшего запись. */
  async createTimeEntry(
    id: number | null,
    dto: CreateTaskTimeEntryDto,
    userId: number
  ): Promise<TaskTimeEntry> {
    const transaction = await this.sequelize.transaction();

    try {
      const targetUserId = dto.userId ?? userId;

      if (id !== null) {
        const task = await this.assertTaskAccess(id, userId, transaction);

        if (targetUserId !== userId) {
          const projectId = await this.getProjectIdByColumnId(
            task.columnId,
            transaction
          );
          const project = await this.projectAccess.assertCanRead(
            projectId,
            userId,
            transaction
          );
          const members = await this.projectAccess.getActiveMemberIds(
            projectId,
            transaction,
            [targetUserId]
          );

          if (
            project.createdById !== targetUserId &&
            !members.includes(targetUserId)
          ) {
            throw new HttpException(
              'Сотрудник не является участником проекта',
              HttpStatus.BAD_REQUEST
            );
          }
        }
      }

      const targetUser = await User.findByPk(targetUserId, {
        attributes: ['id', 'ban'],
        transaction,
        lock: Transaction.LOCK.SHARE
      });

      if (!targetUser || targetUser.ban) {
        throw new HttpException(
          'Сотрудник не найден или заблокирован',
          HttpStatus.BAD_REQUEST
        );
      }

      const comment = dto.comment?.trim() || null;
      const [record] = await this.sequelize.query<TaskTimeEntryRecord>(
        `
          WITH inserted AS (
            INSERT INTO task_time_entries (
              task_id,
              user_id,
              created_by_id,
              duration_minutes,
              comment,
              "createdAt"
            )
            VALUES (:taskId, :userId, :createdById, :durationMinutes, :comment, CURRENT_TIMESTAMP)
            RETURNING id, task_id, user_id, created_by_id, duration_minutes, comment, "createdAt"
          )
          SELECT
            inserted.id,
            inserted.task_id AS "taskId",
            inserted.user_id AS "userId",
            inserted.created_by_id AS "createdById",
            inserted.duration_minutes AS "durationMinutes",
            inserted.comment,
            inserted."createdAt",
            actor.id AS "actorId",
            actor.login AS "actorLogin",
            actor.initial AS "actorInitial",
            actor.image AS "actorImage"
          FROM inserted
          INNER JOIN users actor ON actor.id = inserted.user_id
        `,
        {
          replacements: {
            taskId: id,
            userId: targetUserId,
            createdById: userId,
            durationMinutes: dto.durationMinutes,
            comment
          },
          transaction,
          type: QueryTypes.SELECT
        }
      );
      if (!record) {
        throw new HttpException(
          'Не удалось добавить время выполнения',
          HttpStatus.INTERNAL_SERVER_ERROR
        );
      }

      await transaction.commit();
      return this.mapTaskTimeEntry(record);
    } catch (error) {
      await transaction.rollback();
      if (error instanceof HttpException) throw error;
      this.logger.error('createTimeEntry failed', error);
      throw new HttpException(
        'Ошибка при добавлении времени выполнения',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Создать задачу в колонке
   */
  async create(
    columnId: number,
    dto: CreateTaskDto,
    userId: number
  ): Promise<Task> {
    const transaction = await this.sequelize.transaction();
    try {
      const { projectId, boardId } = await this.getTaskPermissionLocation(
        columnId,
        transaction
      );
      const project = await this.projectAccess.assertCanRead(
        projectId,
        userId,
        transaction
      );
      this.assertTaskCreationAllowed(project, boardId, userId, columnId);

      const startDate = dto.startDate ? new Date(dto.startDate) : new Date();
      const dueDate = dto.dueDate ? new Date(dto.dueDate) : startDate;
      this.assertTaskDateOrder(startDate, dueDate);

      if (dto.assigneeIds?.length) {
        await this.projectAccess.assertAssigneesBelongToProject(
          projectId,
          dto.assigneeIds,
          transaction
        );
      }
      if (dto.controllerIds !== undefined)
        await this.assertControllerIds(
          projectId,
          dto.controllerIds,
          transaction
        );

      if (dto.responsibleIds !== undefined)
        await this.assertResponsibleIds(
          projectId,
          dto.responsibleIds,
          transaction
        );

      const customAttributeValues = await this.normalizeCustomAttributeValues(
        projectId,
        dto.customAttributeValues,
        transaction
      );

      const taskCounter = await this.allocateTaskNumbers(
        projectId,
        1,
        transaction
      );

      // Вставляем новую верхнеуровневую задачу в начало колонки.
      await this.taskRepository.update(
        { order: this.sequelize.literal('"order" + 1') as any },
        {
          where: {
            columnId,
            parentTaskId: null
          },
          transaction
        }
      );

      const task = await this.taskRepository.create(
        {
          taskNumber: taskCounter,
          title: dto.title,
          description: dto.description || '',
          priority: dto.priority || '',
          approvalStatus: dto.approvalStatus || '',
          dueDate,
          startDate,
          customAttributeValues,
          linkedEntity: dto.linkedEntity ?? null,
          columnId,
          order: 0,
          createdById: userId,
          responsibleIds: this.normalizeIds(dto.responsibleIds ?? []),
          timeNormMinutes: dto.timeNormMinutes ?? null,
          controllerIds: this.normalizeIds([
            userId,
            ...(dto.controllerIds ?? [])
          ])
        } as any,
        { transaction }
      );

      // Добавляем исполнителей
      if (dto.assigneeIds?.length) {
        await this.assigneeRepository.bulkCreate(
          dto.assigneeIds.map(uid => ({
            taskId: task.id,
            userId: uid
          })) as any[],
          { transaction }
        );
      }
      // Добавляем теги
      if (dto.tagIds?.length) {
        await this.taskTagRepository.bulkCreate(
          dto.tagIds.map(tagId => ({
            taskId: task.id,
            projectTagId: tagId
          })) as any[],
          { transaction }
        );
      }

      await this.activityEvents.create(
        {
          projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(task.id),
          actionType: ActivityActionType.Created,
          actorUserId: userId,
          changes: this.createdTaskChanges(task, dto.assigneeIds, dto.tagIds),
          metadata: { taskNumber: task.taskNumber }
        },
        { transaction }
      );

      await transaction.commit();
      const result = await this.getById(task.id, userId);

      // WS: уведомляем о создании
      this.wsGateway.emitTaskCreated(boardId, result);

      return result;
    } catch (error) {
      if (!transaction.finished) {
        await transaction.rollback();
      }
      if (error instanceof HttpException) throw error;
      this.logger.error('create task failed', error);
      throw new HttpException(
        'Ошибка при создании задачи',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Создать подзадачу
   */
  async createSubtask(
    parentId: number,
    dto: CreateTaskDto,
    userId: number
  ): Promise<Task> {
    const transaction = await this.sequelize.transaction();
    try {
      const parent = await this.taskRepository.findByPk(parentId, {
        transaction
      });
      if (!parent) {
        throw new HttpException(
          'Родительская задача не найдена',
          HttpStatus.NOT_FOUND
        );
      }

      const { projectId, boardId } = await this.getTaskPermissionLocation(
        parent.columnId,
        transaction
      );
      const project = await this.projectAccess.assertCanRead(
        projectId,
        userId,
        transaction
      );
      this.assertTaskCreationAllowed(project, boardId, userId, parent.columnId);

      const startDate = dto.startDate ? new Date(dto.startDate) : new Date();
      const dueDate = dto.dueDate ? new Date(dto.dueDate) : startDate;
      this.assertTaskDateOrder(startDate, dueDate);

      if (dto.assigneeIds?.length) {
        await this.projectAccess.assertAssigneesBelongToProject(
          projectId,
          dto.assigneeIds,
          transaction
        );
      }
      if (dto.controllerIds !== undefined)
        await this.assertControllerIds(
          projectId,
          dto.controllerIds,
          transaction
        );

      if (dto.responsibleIds !== undefined)
        await this.assertResponsibleIds(
          projectId,
          dto.responsibleIds,
          transaction
        );

      const customAttributeValues = await this.normalizeCustomAttributeValues(
        projectId,
        dto.customAttributeValues,
        transaction
      );

      const taskCounter = await this.allocateTaskNumbers(
        projectId,
        1,
        transaction
      );

      const task = await this.taskRepository.create(
        {
          taskNumber: taskCounter,
          title: dto.title,
          description: dto.description || '',
          priority: dto.priority || '',
          approvalStatus: dto.approvalStatus || '',
          dueDate,
          startDate,
          customAttributeValues,
          linkedEntity: dto.linkedEntity ?? null,
          columnId: parent.columnId,
          parentTaskId: parentId,
          order: 0,
          createdById: userId,
          responsibleIds: this.normalizeIds(dto.responsibleIds ?? []),
          timeNormMinutes: dto.timeNormMinutes ?? null,
          controllerIds: this.normalizeIds([
            userId,
            ...(dto.controllerIds ?? [])
          ])
        } as any,
        { transaction }
      );

      if (dto.assigneeIds?.length) {
        await this.assigneeRepository.bulkCreate(
          dto.assigneeIds.map(uid => ({
            taskId: task.id,
            userId: uid
          })) as any[],
          { transaction }
        );
      }

      if (dto.tagIds?.length) {
        await this.taskTagRepository.bulkCreate(
          dto.tagIds.map(tagId => ({
            taskId: task.id,
            projectTagId: tagId
          })) as any[],
          { transaction }
        );
      }

      await this.activityEvents.create(
        {
          projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(task.id),
          actionType: ActivityActionType.Created,
          actorUserId: userId,
          changes: this.createdTaskChanges(task, dto.assigneeIds, dto.tagIds),
          metadata: {
            taskNumber: task.taskNumber,
            parentTaskId: parent.id
          }
        },
        { transaction }
      );

      await this.activityEvents.create(
        {
          projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(parent.id),
          actionType: ActivityActionType.Updated,
          actorUserId: userId,
          changes: [],
          metadata: {
            eventType: 'subtask_created',
            subtaskId: task.id,
            subtaskTitle: task.title,
            taskNumber: task.taskNumber
          }
        },
        { transaction }
      );

      await transaction.commit();
      const result = await this.getById(task.id, userId);

      // WS: уведомляем о создании подзадачи
      this.wsGateway.emitTaskCreated(boardId, result);

      return result;
    } catch (error) {
      if (!transaction.finished) {
        await transaction.rollback();
      }
      if (error instanceof HttpException) throw error;
      this.logger.error('createSubtask failed', error);
      throw new HttpException(
        `Ошибка при создании подзадачи: ${error instanceof Error ? error.message : String(error)}`,
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Получить подзадачи
   */
  async getSubtasks(parentId: number, userId: number): Promise<Task[]> {
    try {
      const parent = await this.assertTaskAccess(
        parentId,
        userId,
        undefined,
        false,
        true
      );
      const { board } = await this.getColumnLocation(
        parent.columnId,
        undefined,
        true
      );
      const archive =
        parent.deletedAt || board.deletedAt ? 'archived' : 'active';

      return await this.taskRepository.findAll({
        ...this.archiveTaskOptions(archive, Boolean(board.deletedAt)),
        where: {
          ...this.archiveTaskOptions(archive, Boolean(board.deletedAt)).where,
          parentTaskId: parentId
        },
        include: this.taskIncludes(archive, Boolean(board.deletedAt)),
        order: [['createdAt', 'ASC']]
      });
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('getSubtasks failed', error);
      throw new HttpException(
        'Ошибка при получении подзадач',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /** Проверяет непустое назначение действующих участников через общий источник проекта. */
  private async assertControllerIds(
    projectId: number,
    ids: number[],
    transaction: Transaction
  ): Promise<void> {
    if (
      !Array.isArray(ids) ||
      !ids.length ||
      ids.length > 500 ||
      ids.some(id => !Number.isSafeInteger(id) || id < 1) ||
      new Set(ids).size !== ids.length
    )
      throw new HttpException(
        'У задачи должен быть хотя бы один контроллер; список должен содержать уникальные ID пользователей',
        HttpStatus.BAD_REQUEST
      );

    const activeIds = await this.projectAccess.getActiveMemberIds(
      projectId,
      transaction,
      ids
    );
    if (ids.some(id => !activeIds.includes(id)))
      throw new HttpException(
        'Контроллерами могут быть только активные участники проекта',
        HttpStatus.BAD_REQUEST
      );
  }

  /** Ответственные выбираются из того же действующего состава проекта, что контроллеры. */
  private async assertResponsibleIds(
    projectId: number,
    ids: number[],
    transaction: Transaction
  ): Promise<void> {
    if (
      !Array.isArray(ids) ||
      ids.length > 500 ||
      ids.some(id => !Number.isSafeInteger(id) || id < 1) ||
      new Set(ids).size !== ids.length
    ) {
      throw new HttpException(
        'Список ответственных должен содержать уникальные ID пользователей',
        HttpStatus.BAD_REQUEST
      );
    }

    if (!ids.length) return;

    const members = await this.projectAccess.getActiveMemberIds(
      projectId,
      transaction,
      ids
    );
    if (ids.some(id => !members.includes(id))) {
      throw new HttpException(
        'Ответственными могут быть только активные участники проекта',
        HttpStatus.BAD_REQUEST
      );
    }
  }

  /** Ограничение создания одинаково действует для задач и подзадач. */
  private assertTaskCreationAllowed(
    project: Project,
    boardId: number,
    userId: number,
    columnId: number
  ): void {
    const permissions = getTaskPermissionsForBoard(
      project?.taskPermissions,
      boardId
    );
    if (!canCreateProjectTask(permissions, userId, columnId)) {
      throw new HttpException(
        'Вы не можете создавать задачи в этой колонке',
        HttpStatus.FORBIDDEN
      );
    }
  }

  /** Определяет роли пользователя после проверки его доступа к проекту. */
  private getTaskRoles(
    task: Task,
    userId: number,
    assigned: boolean
  ): ProjectTaskRole[] {
    const roles: ProjectTaskRole[] = [];
    if ((task.controllerIds ?? [task.createdById]).includes(userId))
      roles.push('controller');
    if ((task.responsibleIds ?? []).includes(userId)) roles.push('responsible');
    if (assigned) roles.push('assignee');

    return roles.length ? roles : ['otherMember'];
  }

  /** Использует пакетные назначения при применении графика и одиночные при редактировании. */
  private async isTaskAssignee(
    task: Task,
    userId: number,
    transaction: Transaction,
    context?: TaskAccessContext
  ): Promise<boolean> {
    if (context && !context.assigneeTaskIds) {
      const assignments = await this.assigneeRepository.findAll({
        attributes: ['taskId'],
        where: { taskId: { [Op.in]: [...context.tasksById.keys()] }, userId },
        order: [['taskId', 'ASC']],
        transaction,
        lock: transaction.LOCK.SHARE
      });
      context.assigneeTaskIds = new Set(
        assignments.map(assignment => assignment.taskId)
      );
    }

    return context
      ? context.assigneeTaskIds!.has(task.id)
      : Boolean(
          await this.assigneeRepository.findOne({
            where: { taskId: task.id, userId },
            transaction,
            lock: transaction.LOCK.SHARE
          })
        );
  }

  /** Отличает права на атрибуты от назначения людей и управления самой задачей. */
  private async assertCanEditTaskFields(
    task: Task,
    dto: UpdateTaskDto,
    userId: number,
    transaction: Transaction,
    context?: TaskAccessContext
  ): Promise<void> {
    const controller = (task.controllerIds ?? [task.createdById]).includes(
      userId
    );
    const responsible = (task.responsibleIds ?? []).includes(userId);
    const attributeFields = new Set<string>([
      'linkedEntity',
      'dueDate',
      'startDate',
      'priority',
      'approvalStatus',
      'timeNormMinutes',
      'tagIds',
      'parentTaskId',
      'customAttributeValues',
      'customAttributeChanges'
    ]);
    const fields = Object.entries(dto)
      .filter(([, value]) => value !== undefined)
      .map(([field]) => field);

    if (
      fields.some(
        field =>
          field !== 'description' &&
          !attributeFields.has(field) &&
          !controller &&
          !(field === 'assigneeIds' && responsible)
      )
    ) {
      throw new HttpException(
        'У вас нет права изменять эти поля задачи',
        HttpStatus.FORBIDDEN
      );
    }

    const attributes = fields.filter(field => attributeFields.has(field));
    if (!attributes.length) return;

    const { projectId, board } = await this.getColumnLocation(
      task.columnId,
      transaction,
      false,
      context
    );
    const project = await this.projectAccess.assertCanRead(
      projectId,
      userId,
      transaction,
      context?.projectAccess
    );
    const assigned = await this.isTaskAssignee(
      task,
      userId,
      transaction,
      context
    );
    const roles = this.getTaskRoles(task, userId, assigned);
    if (
      canEditProjectTaskAttributes(
        getTaskPermissionsForBoard(project?.taskPermissions, board.id),
        roles
      )
    )
      return;

    // Личную дату начала по-прежнему может менять исполнитель.
    if (assigned && attributes.every(field => field === 'startDate')) return;

    throw new HttpException(
      'Ваша роль не может изменять атрибуты этой задачи',
      HttpStatus.FORBIDDEN
    );
  }
  /**
   * Обновить задачу
   */
  async update(id: number, dto: UpdateTaskDto, userId: number): Promise<Task> {
    if (
      dto.customAttributeValues !== undefined &&
      dto.customAttributeChanges !== undefined
    ) {
      throw new HttpException(
        'Передайте либо полный набор атрибутов, либо отдельные изменения',
        HttpStatus.BAD_REQUEST
      );
    }

    const transaction = await this.sequelize.transaction();
    try {
      const task = await this.assertTaskAccess(id, userId, transaction, true);
      await this.assertCanEditTaskFields(task, dto, userId, transaction);
      const projectId = await this.getProjectIdByColumnId(
        task.columnId,
        transaction
      );

      if (dto.controllerIds !== undefined)
        await this.assertControllerIds(
          projectId,
          dto.controllerIds,
          transaction
        );

      if (dto.responsibleIds !== undefined)
        await this.assertResponsibleIds(
          projectId,
          dto.responsibleIds,
          transaction
        );

      // Перенос ручного начала не сдвигает требуемый срок: просрочку показываем в ПЗ.
      // Новый срок по-прежнему проверяем относительно выбранного начала.
      if (dto.dueDate !== undefined) {
        this.assertTaskDateOrder(
          dto.startDate !== undefined ? dto.startDate : task.startDate,
          dto.dueDate !== undefined ? dto.dueDate : task.dueDate
        );
      }

      if (dto.assigneeIds?.length) {
        await this.projectAccess.assertAssigneesBelongToProject(
          projectId,
          dto.assigneeIds,
          transaction
        );
      }
      // Объединяем после блокировки задачи, чтобы не стереть параллельные изменения других полей.
      const requestedAttributes =
        dto.customAttributeChanges === undefined
          ? dto.customAttributeValues
          : { ...task.customAttributeValues, ...dto.customAttributeChanges };

      const customAttributeValues =
        requestedAttributes === undefined
          ? undefined
          : await this.normalizeCustomAttributeValues(
              projectId,
              requestedAttributes,
              transaction
            );
      const before = {
        responsibleIds: this.normalizeIds(task.responsibleIds ?? []),
        timeNormMinutes: task.timeNormMinutes,
        controllerIds: this.normalizeIds(
          task.controllerIds ?? [task.createdById]
        ),
        linkedEntity: task.linkedEntity,
        title: task.title,
        description: task.description,
        priority: task.priority,
        dueDate: this.normalizeDate(task.dueDate),
        startDate: this.normalizeDate(task.startDate),
        customAttributeValues: task.customAttributeValues,
        approvalStatus: task.approvalStatus,
        columnId: task.columnId,
        order: task.order,
        parentTaskId: task.parentTaskId,
        assigneeIds:
          dto.assigneeIds === undefined
            ? undefined
            : await this.getAssigneeIds(id, transaction),
        tagIds:
          dto.tagIds === undefined
            ? undefined
            : await this.getTagIds(id, transaction)
      };

      if (
        dto.parentTaskId !== undefined &&
        dto.parentTaskId !== task.parentTaskId
      ) {
        await this.prepareParentTaskChange(
          task,
          dto.parentTaskId,
          transaction,
          userId
        );
      }

      if (dto.title !== undefined) task.title = dto.title;
      if (dto.controllerIds !== undefined)
        task.controllerIds = this.normalizeIds(dto.controllerIds);
      if (dto.responsibleIds !== undefined)
        task.responsibleIds = this.normalizeIds(dto.responsibleIds);
      if (dto.timeNormMinutes !== undefined)
        task.timeNormMinutes = dto.timeNormMinutes;
      if (dto.linkedEntity !== undefined) task.linkedEntity = dto.linkedEntity;
      if (dto.description !== undefined) task.description = dto.description;
      if (dto.priority !== undefined) task.priority = dto.priority;
      if (dto.dueDate !== undefined) task.dueDate = dto.dueDate as any;
      if (dto.startDate !== undefined) {
        if (before.startDate !== this.normalizeDate(dto.startDate))
          task.startDateRevision = (Number(task.startDateRevision) || 0) + 1;
        task.startDate = dto.startDate as any;
      }
      if (customAttributeValues !== undefined) {
        task.customAttributeValues = customAttributeValues;
      }
      if (dto.approvalStatus !== undefined)
        task.approvalStatus = dto.approvalStatus;
      if (dto.parentTaskId !== undefined) task.parentTaskId = dto.parentTaskId;

      // Версия снимка меняется также при правках только исполнителей или тегов.
      task.changed('updatedAt', true);
      await task.save({ transaction });

      // Обновляем исполнителей
      if (dto.assigneeIds !== undefined) {
        await this.assigneeRepository.destroy({
          where: { taskId: id },
          transaction
        });
        if (dto.assigneeIds.length) {
          await this.assigneeRepository.bulkCreate(
            dto.assigneeIds.map(uid => ({ taskId: id, userId: uid })) as any[],
            { transaction }
          );
        }
      }

      // Обновляем теги
      if (dto.tagIds !== undefined) {
        await this.taskTagRepository.destroy({
          where: { taskId: id },
          transaction
        });
        if (dto.tagIds.length) {
          await this.taskTagRepository.bulkCreate(
            dto.tagIds.map(tagId => ({
              taskId: id,
              projectTagId: tagId
            })) as any[],
            { transaction }
          );
        }
      }

      const changedFields: Record<string, { before: unknown; after: unknown }> =
        {};
      if (dto.linkedEntity !== undefined) {
        changedFields.linkedEntity = {
          before: before.linkedEntity,
          after: task.linkedEntity
        };
      }
      if (dto.title !== undefined) {
        changedFields.title = { before: before.title, after: task.title };
      }
      if (dto.description !== undefined) {
        changedFields.description = {
          before: this.normalizeDescription(before.description),
          after: this.normalizeDescription(task.description)
        };
      }
      if (dto.priority !== undefined) {
        changedFields.priority = {
          before: before.priority,
          after: task.priority
        };
      }
      if (dto.dueDate !== undefined) {
        changedFields.dueDate = {
          before: before.dueDate,
          after: this.normalizeDate(task.dueDate)
        };
      }
      if (dto.startDate !== undefined) {
        changedFields.startDate = {
          before: before.startDate,
          after: this.normalizeDate(task.startDate)
        };
      }
      if (customAttributeValues !== undefined) {
        changedFields.customAttributeValues = {
          before: before.customAttributeValues,
          after: task.customAttributeValues
        };
      }
      if (dto.approvalStatus !== undefined) {
        changedFields.approvalStatus = {
          before: before.approvalStatus,
          after: task.approvalStatus
        };
      }
      if (dto.parentTaskId !== undefined) {
        changedFields.parentTaskId = {
          before: before.parentTaskId,
          after: task.parentTaskId
        };
        changedFields.columnId = {
          before: before.columnId,
          after: task.columnId
        };
        changedFields.order = {
          before: before.order,
          after: task.order
        };
      }
      if (dto.assigneeIds !== undefined) {
        changedFields.assigneeIds = {
          before: before.assigneeIds,
          after: this.normalizeIds(dto.assigneeIds)
        };
      }
      if (dto.controllerIds !== undefined) {
        changedFields.controllerIds = {
          before: before.controllerIds,
          after: this.normalizeIds(task.controllerIds)
        };
      }
      if (dto.responsibleIds !== undefined) {
        changedFields.responsibleIds = {
          before: before.responsibleIds,
          after: task.responsibleIds
        };
      }
      if (dto.timeNormMinutes !== undefined) {
        changedFields.timeNormMinutes = {
          before: before.timeNormMinutes,
          after: task.timeNormMinutes
        };
      }
      if (dto.tagIds !== undefined) {
        changedFields.tagIds = {
          before: before.tagIds,
          after: this.normalizeIds(dto.tagIds)
        };
      }

      const changes = this.activityEvents.buildChanges(changedFields);
      if (changes.length) {
        await this.activityEvents.create(
          {
            projectId,
            entityType: ActivityEntityType.Task,
            entityId: String(task.id),
            actionType: ActivityActionType.Updated,
            actorUserId: userId,
            changes,
            metadata: { taskNumber: task.taskNumber }
          },
          { transaction }
        );
      }

      await transaction.commit();
      const result = await this.getById(id, userId);

      // WS: уведомляем об обновлении
      const boardId = await this.getBoardIdByColumnId(result.columnId);
      this.wsGateway.emitTaskUpdated(boardId, result);

      return result;
    } catch (error) {
      if (!transaction.finished) {
        await transaction.rollback();
      }
      if (error instanceof HttpException) throw error;
      this.logger.error('update task failed', error);
      throw new HttpException(
        'Ошибка при обновлении задачи',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Проверяет смену родителя и подготавливает порядок корневых карточек.
   * Переносить разрешено только листовую задачу внутри текущей доски.
   */
  private async prepareParentTaskChange(
    task: Task,
    parentTaskId: number | null,
    transaction: Transaction,
    userId: number
  ): Promise<void> {
    const childTask = await this.taskRepository.findOne({
      where: { parentTaskId: task.id },
      attributes: ['id'],
      transaction,
      lock: transaction.LOCK.UPDATE
    });
    if (childTask) {
      throw new HttpException(
        'Нельзя изменить родителя задачи, у которой есть подзадачи',
        HttpStatus.BAD_REQUEST
      );
    }

    if (parentTaskId === null) {
      if (!task.parentTaskId) return;

      // Откреплённая подзадача становится верхнеуровневой рядом с родителем.
      const currentParent = await this.taskRepository.findByPk(
        task.parentTaskId,
        {
          transaction,
          lock: transaction.LOCK.UPDATE
        }
      );
      if (!currentParent) {
        throw new HttpException(
          'Родительская задача не найдена',
          HttpStatus.NOT_FOUND
        );
      }

      await this.assertTasksCanMoveColumns(
        [task],
        currentParent.columnId,
        userId,
        transaction
      );
      await this.placeTaskInColumn(
        task,
        currentParent.columnId,
        currentParent.order + 1,
        transaction
      );
      return;
    }

    if (parentTaskId === task.id) {
      throw new HttpException(
        'Задача не может быть родительской для самой себя',
        HttpStatus.BAD_REQUEST
      );
    }

    const nextParent = await this.taskRepository.findByPk(parentTaskId, {
      transaction,
      lock: transaction.LOCK.UPDATE
    });
    if (!nextParent) {
      throw new HttpException(
        'Родительская задача не найдена',
        HttpStatus.NOT_FOUND
      );
    }
    if (nextParent.parentTaskId) {
      throw new HttpException(
        'Родительской может быть только верхнеуровневая задача',
        HttpStatus.BAD_REQUEST
      );
    }

    const [taskBoardId, parentBoardId] = await Promise.all([
      this.getBoardIdByColumnId(task.columnId, transaction),
      this.getBoardIdByColumnId(nextParent.columnId, transaction)
    ]);
    if (!taskBoardId || !parentBoardId || taskBoardId !== parentBoardId) {
      throw new HttpException(
        'Родительская задача должна находиться на той же доске',
        HttpStatus.BAD_REQUEST
      );
    }

    if (!task.parentTaskId) {
      // Карточка исчезает из корневого списка, поэтому закрываем разрыв в order.
      await this.normalizeColumnWithoutTask(
        task.columnId,
        task.id,
        transaction
      );
    }
    task.order = 0;
  }

  private async getTaskHierarchy(
    root: Task,
    transaction: Transaction,
    includeArchived = false
  ): Promise<Task[]> {
    const hierarchy: Task[] = [root];
    let parentIds = [root.id];

    while (parentIds.length) {
      const children = await this.taskRepository.findAll({
        ...(includeArchived ? { paranoid: false } : {}),
        where: { parentTaskId: parentIds },
        order: [
          ['parentTaskId', 'ASC'],
          ['order', 'ASC'],
          ['id', 'ASC']
        ],
        transaction,
        lock: transaction.LOCK.UPDATE
      });
      if (!children.length) break;
      hierarchy.push(...children);
      parentIds = children.map(child => child.id);
    }

    return hierarchy;
  }

  /** Сохраняет порядок одним запросом; legacy-строки проходят прежний hook. */
  private async persistTaskOrders(
    orders: Map<Task, number>,
    transaction: Transaction
  ): Promise<void> {
    const changed = [...orders].filter(([task, order]) => task.order !== order);
    const batch = new Map<number, number>();
    for (const [task, order] of changed) {
      if (!task.controllerIds?.length) {
        // BeforeValidate восстанавливает контроллера; этот путь нельзя обойти SQL.
        await task.update({ order }, { transaction });
      } else {
        batch.set(task.id, order);
      }
    }
    if (!batch.size) return;

    const updatedAt = new Date();
    await this.sequelize.query(
      'UPDATE tasks AS task SET "order" = requested.position, "updatedAt" = $updatedAt ' +
        'FROM unnest($ids::int[], $orders::int[]) AS requested(id, position) ' +
        'WHERE task.id = requested.id AND task."deletedAt" IS NULL',
      {
        bind: {
          ids: [...batch.keys()],
          orders: [...batch.values()],
          updatedAt
        },
        transaction
      }
    );
    for (const [task, order] of changed) {
      if (batch.has(task.id)) Object.assign(task, { order, updatedAt });
    }
  }

  private async normalizeColumnWithoutTask(
    columnId: number,
    taskId: number,
    transaction: Transaction
  ): Promise<void> {
    const tasks = await this.taskRepository.findAll({
      where: {
        columnId,
        parentTaskId: null,
        id: { [Op.ne]: taskId }
      },
      order: [
        ['order', 'ASC'],
        ['id', 'ASC']
      ],
      transaction,
      lock: transaction.LOCK.UPDATE
    });

    await this.persistTaskOrders(
      new Map(tasks.map((task, index) => [task, index])),
      transaction
    );
  }

  private async placeTaskInColumn(
    task: Task,
    columnId: number,
    requestedOrder: number,
    transaction: Transaction
  ): Promise<number> {
    const tasks = await this.taskRepository.findAll({
      where: {
        columnId,
        parentTaskId: null,
        id: { [Op.ne]: task.id }
      },
      order: [
        ['order', 'ASC'],
        ['id', 'ASC']
      ],
      transaction,
      lock: transaction.LOCK.UPDATE
    });
    const order = Math.max(0, Math.min(requestedOrder, tasks.length));

    await this.persistTaskOrders(
      new Map(
        tasks.map((item, index) => [item, index < order ? index : index + 1])
      ),
      transaction
    );

    task.columnId = columnId;
    task.order = order;
    await task.save({ transaction });
    return order;
  }

  /** Проверяет выход и вход задачи по правилам исходного и целевого проектов. */
  private async assertTasksCanMoveColumns(
    tasks: Task[],
    targetColumnId: number,
    userId: number,
    transaction: Transaction
  ): Promise<void> {
    const leaving = tasks.filter(task => task.columnId !== targetColumnId);
    if (!leaving.length) return;

    const columnIds = [
      ...new Set([targetColumnId, ...leaving.map(task => task.columnId)])
    ];
    const locations = new Map<number, TaskColumnLocation>();
    for (const id of columnIds)
      locations.set(id, await this.getColumnLocation(id, transaction));

    const projectIds = [
      ...new Set([...locations.values()].map(location => location.projectId))
    ];
    const access = await this.projectAccess.loadReadAccess(
      projectIds,
      userId,
      transaction
    );
    const targetLocation = locations.get(targetColumnId)!;
    const target = await this.projectAccess.assertCanRead(
      targetLocation.projectId,
      userId,
      transaction,
      access
    );
    const memberships = await this.assigneeRepository.findAll({
      where: { userId, taskId: { [Op.in]: leaving.map(task => task.id) } },
      attributes: ['taskId'],
      transaction,
      lock: Transaction.LOCK.SHARE
    });
    const assigned = new Set(memberships.map(membership => membership.taskId));

    // Включая подзадачи, которые фактически покидают исходные колонки.
    for (const task of leaving) {
      const sourceLocation = locations.get(task.columnId)!;
      const source = await this.projectAccess.assertCanRead(
        sourceLocation.projectId,
        userId,
        transaction,
        access
      );
      const roles = this.getTaskRoles(task, userId, assigned.has(task.id));

      if (
        !canMoveProjectTask(
          getTaskPermissionsForBoard(
            source.taskPermissions,
            sourceLocation.board.id
          ),
          roles,
          'moveFromColumnIds',
          task.columnId
        )
      ) {
        throw new HttpException(
          'Ваша роль не может переносить задачи из этой колонки',
          HttpStatus.FORBIDDEN
        );
      }
      if (
        !canMoveProjectTask(
          getTaskPermissionsForBoard(
            target.taskPermissions,
            targetLocation.board.id
          ),
          roles,
          'moveToColumnIds',
          targetColumnId
        )
      ) {
        throw new HttpException(
          'Ваша роль не может переносить задачи в эту колонку',
          HttpStatus.FORBIDDEN
        );
      }
    }
  }
  /**
   * Перемещает задачу в колонку с проверкой каждого фактического выхода.
   * Внутри доски подзадачи перемещаются независимо; между досками переносится иерархия.
   */
  async move(id: number, dto: MoveTaskDto, userId: number): Promise<Task> {
    const transaction = await this.sequelize.transaction();
    try {
      const task = await this.assertTaskAccess(id, userId, transaction, true);
      const isSubtask = Boolean(task.parentTaskId);
      const source = await this.getColumnLocation(task.columnId, transaction);
      const target = await this.assertColumnAccess(
        dto.columnId,
        userId,
        transaction
      );
      const isCrossProject = source.projectId !== target.projectId;
      const isCrossBoard = source.board.id !== target.board.id;

      if (isSubtask && isCrossBoard) {
        throw new HttpException(
          'Подзадачу можно перемещать только между колонками текущей доски',
          HttpStatus.BAD_REQUEST
        );
      }

      const hierarchy =
        !isSubtask && isCrossBoard
          ? await this.getTaskHierarchy(task, transaction)
          : [task];
      await this.assertTasksCanMoveColumns(
        hierarchy,
        dto.columnId,
        userId,
        transaction
      );
      const taskIds = hierarchy.map(item => item.id);
      const beforeMove = new Map(
        hierarchy.map(item => [
          item.id,
          {
            columnId: item.columnId,
            order: item.order,
            taskNumber: item.taskNumber
          }
        ])
      );
      const fromColumnId = task.columnId;

      if (isCrossProject) {
        const controllerIds = [
          ...new Set(
            hierarchy.flatMap(item => item.controllerIds ?? [item.createdById])
          )
        ];
        await this.assertControllerIds(
          target.projectId,
          controllerIds,
          transaction
        );

        await this.assertResponsibleIds(
          target.projectId,
          this.normalizeIds(
            hierarchy.flatMap(item => item.responsibleIds ?? [])
          ),
          transaction
        );

        const assignees = await this.assigneeRepository.findAll({
          attributes: ['userId'],
          where: { taskId: { [Op.in]: taskIds } },
          transaction
        });
        const assigneeIds = assignees.map(assignee => assignee.userId);
        if (assigneeIds.length) {
          await this.projectAccess.assertAssigneesBelongToProject(
            target.projectId,
            assigneeIds,
            transaction
          );
        }
      }

      if (!isSubtask && fromColumnId !== dto.columnId) {
        await this.normalizeColumnWithoutTask(
          fromColumnId,
          task.id,
          transaction
        );
      }

      let order = task.order;
      if (isSubtask) {
        task.columnId = dto.columnId;
      } else {
        order = await this.placeTaskInColumn(
          task,
          dto.columnId,
          dto.order,
          transaction
        );
      }

      for (const child of hierarchy.slice(1)) {
        child.columnId = dto.columnId;
      }

      if (isCrossProject) {
        const firstTaskNumber = await this.allocateTaskNumbers(
          target.projectId,
          hierarchy.length,
          transaction
        );

        hierarchy.forEach((item, index) => {
          item.taskNumber = firstTaskNumber + index;
          // Определения кастомных полей принадлежат исходному проекту.
          item.customAttributeValues = {};
        });

        await this.taskTagRepository.destroy({
          where: { taskId: taskIds },
          transaction
        });
      }

      await Promise.all(hierarchy.map(item => item.save({ transaction })));

      for (const item of hierarchy) {
        const previous = beforeMove.get(item.id);
        const changes = this.activityEvents.buildChanges({
          projectId: {
            before: source.projectId,
            after: target.projectId
          },
          boardId: {
            before: source.board.id,
            after: target.board.id
          },
          columnId: {
            before: previous.columnId,
            after: item.columnId
          },
          order: {
            before: previous.order,
            after: item.order
          },
          taskNumber: {
            before: previous.taskNumber,
            after: item.taskNumber
          }
        });

        if (!changes.length) continue;

        const event = {
          entityType: ActivityEntityType.Task,
          entityId: String(item.id),
          actionType: ActivityActionType.Moved,
          actorUserId: userId,
          changes,
          metadata: {
            rootTaskId: task.parentTaskId || task.id,
            hierarchySize: hierarchy.length
          }
        };

        if (isCrossProject) {
          await this.activityEvents.create(
            {
              ...event,
              projectId: source.projectId,
              metadata: { ...event.metadata, direction: 'out' }
            },
            { transaction }
          );
        }

        await this.activityEvents.create(
          {
            ...event,
            projectId: target.projectId,
            metadata: {
              ...event.metadata,
              direction: isCrossProject ? 'in' : 'within'
            }
          },
          { transaction }
        );
      }

      await transaction.commit();
      const result = await this.getById(id, userId);

      if (isCrossBoard) {
        this.wsGateway.emitTaskRelocated(source.board.id, target.board.id, {
          task: result,
          taskIds,
          fromProjectId: source.projectId,
          toProjectId: target.projectId,
          fromBoardId: source.board.id,
          toBoardId: target.board.id,
          fromColumnId,
          toColumnId: dto.columnId,
          order
        });
      } else {
        this.wsGateway.emitTaskMoved(target.board.id, {
          taskId: id,
          taskIds,
          fromColumnId,
          toColumnId: dto.columnId,
          order
        });
      }

      return result;
    } catch (error) {
      if (!transaction.finished) {
        await transaction.rollback();
      }
      if (error instanceof HttpException) throw error;
      this.logger.error('move task failed', error);
      throw new HttpException(
        'Ошибка при перемещении задачи',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Soft delete задачи
   */
  async delete(id: number, userId: number): Promise<void> {
    const transaction = await this.sequelize.transaction();
    try {
      const task = await this.assertTaskAccess(id, userId, transaction);
      const projectId = await this.getProjectIdByColumnId(
        task.columnId,
        transaction
      );

      const boardId = await this.getBoardIdByColumnId(task.columnId);
      const hierarchy = await this.getTaskHierarchy(task, transaction);
      // Дочерние задачи тоже остаются в архиве, а не теряются из-за скрытого родителя.
      await this.taskRepository.destroy({
        where: { id: { [Op.in]: hierarchy.map(item => item.id) } },
        transaction
      });
      await this.activityEvents.create(
        {
          projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(task.id),
          actionType: ActivityActionType.Deleted,
          actorUserId: userId,
          changes: this.activityEvents.buildChanges({
            title: { before: task.title, after: null },
            columnId: { before: task.columnId, after: null },
            parentTaskId: { before: task.parentTaskId, after: null }
          }),
          metadata: { taskNumber: task.taskNumber }
        },
        { transaction }
      );
      await transaction.commit();

      // WS: уведомляем об удалении
      this.wsGateway.emitTaskDeleted(boardId, id);
    } catch (error) {
      if (!transaction.finished) {
        await transaction.rollback();
      }
      if (error instanceof HttpException) throw error;
      this.logger.error('delete task failed', error);
      throw new HttpException(
        'Ошибка при удалении задачи',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /** Восстанавливает задачу и её подзадачи в исходных колонках активной доски. */
  async restore(id: number, userId: number): Promise<Task> {
    const boardId = await this.sequelize.transaction(async transaction => {
      const task = await this.assertTaskAccess(
        id,
        userId,
        transaction,
        true,
        true
      );
      const { board } = await this.getColumnLocation(
        task.columnId,
        transaction,
        true
      );
      if (board.deletedAt)
        throw new HttpException(
          'Сначала верните доску из архива',
          HttpStatus.BAD_REQUEST
        );
      if (!task.deletedAt) return null;

      if (task.parentTaskId) {
        const parent = await this.taskRepository.findByPk(task.parentTaskId, {
          transaction,
          paranoid: false
        });
        if (parent?.deletedAt)
          throw new HttpException(
            'Сначала верните родительскую задачу из архива',
            HttpStatus.BAD_REQUEST
          );
      }
      const hierarchy = await this.getTaskHierarchy(task, transaction, true);
      await this.taskRepository.restore({
        where: { id: { [Op.in]: hierarchy.map(item => item.id) } },
        transaction
      });
      await this.activityEvents.create(
        {
          projectId: board.projectId,
          entityType: ActivityEntityType.Task,
          entityId: String(id),
          actionType: ActivityActionType.Updated,
          actorUserId: userId,
          changes: this.activityEvents.buildChanges({
            archived: { before: true, after: false }
          }),
          metadata: { taskNumber: task.taskNumber }
        },
        { transaction }
      );

      return board.id;
    });
    const restoredTask = await this.getById(id, userId);
    if (boardId !== null) this.wsGateway.emitTaskCreated(boardId, restoredTask);

    return restoredTask;
  }

  /**
   * Получить Presigned URL для прямой загрузки в MinIO
   */
  async generatePresignedUrl(
    taskId: number,
    dto: CreateAttachmentDto,
    userId: number,
    req?: Request
  ): Promise<{ presignedUrl: string; objectName: string }> {
    try {
      await this.assertTaskAccess(taskId, userId);

      const ext = dto.fileName.split('.').pop() || 'bin';
      const objectName = `tasks/${taskId}/${uuidv4()}.${ext}`;

      const presignedUrl = await this.s3Service.getPresignedPutUrl(
        objectName,
        req
      );

      return { presignedUrl, objectName };
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('generatePresignedUrl failed', error);
      throw new HttpException(
        'Ошибка при генерации URL для загрузки',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Подтвердить успешную загрузку и привязать к задаче
   */
  async confirmAttachment(
    taskId: number,
    dto: CreateAttachmentDto,
    userId: number
  ): Promise<TaskAttachment> {
    try {
      const task = await this.assertTaskAccess(taskId, userId);
      if (!dto.objectName) {
        throw new HttpException(
          'Не передан objectName',
          HttpStatus.BAD_REQUEST
        );
      }

      // Проверяем, что файл реально загружен в MinIO
      const exists = await this.s3Service.exists(dto.objectName);
      if (!exists) {
        throw new HttpException(
          'Файл не найден в хранилище. Загрузите файл перед подтверждением.',
          HttpStatus.BAD_REQUEST
        );
      }

      const attachment = await this.attachmentRepository.create({
        taskId,
        fileName: dto.fileName,
        objectName: dto.objectName,
        mimeType: dto.mimeType,
        size: dto.size,
        uploadedById: userId
      } as any);

      const boardId = await this.getBoardIdByColumnId(task.columnId);
      const updatedTask = await this.getById(taskId, userId);
      this.wsGateway.emitTaskUpdated(boardId, updatedTask);

      return attachment;
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('confirmAttachment failed', error);
      throw new HttpException(
        'Ошибка при подтверждении вложения',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }

  /**
   * Удалить вложение
   */
  async deleteAttachment(
    taskId: number,
    attachmentId: number,
    userId: number
  ): Promise<void> {
    try {
      await this.assertTaskAccess(taskId, userId);
      const attachment = await this.attachmentRepository.findOne({
        where: { id: attachmentId, taskId }
      });
      if (!attachment) {
        throw new HttpException('Вложение не найдено', HttpStatus.NOT_FOUND);
      }

      await this.s3Service.removeObject(attachment.objectName);
      await attachment.destroy();

      const task = await this.taskRepository.findByPk(taskId);
      if (task) {
        const boardId = await this.getBoardIdByColumnId(task.columnId);
        const updatedTask = await this.getById(taskId, userId);
        this.wsGateway.emitTaskUpdated(boardId, updatedTask);
      }
    } catch (error) {
      if (error instanceof HttpException) throw error;
      this.logger.error('deleteAttachment failed', error);
      throw new HttpException(
        'Ошибка при удалении вложения',
        HttpStatus.INTERNAL_SERVER_ERROR
      );
    }
  }
}
