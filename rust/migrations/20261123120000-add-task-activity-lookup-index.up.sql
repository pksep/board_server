-- The runner creates the index separately, outside a transaction.
CREATE OR REPLACE FUNCTION public.activity_task_entity_id(value text)
RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $fn$
BEGIN
    IF pg_catalog.pg_input_is_valid(value, 'integer') THEN
        RETURN value::integer;
    END IF;
    RETURN NULL;
END;
$fn$;
