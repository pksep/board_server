DROP INDEX CONCURRENTLY IF EXISTS public.activity_events_task_lookup_idx;
-- Keep the safe conversion used by live reads after index rollback.
