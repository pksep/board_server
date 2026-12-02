SELECT jsonb_build_object('id',c.id,'boardId',c.board_id,'title',c.title,'color',c.color,'status',c.status,
    'movePermission',c.move_permission,'order',c."order",'createdAt',c."createdAt",'updatedAt',c."updatedAt",'deletedAt',c."deletedAt")
FROM board_columns c WHERE c.board_id=$1 AND c."deletedAt" IS NULL ORDER BY c."order",c.id
