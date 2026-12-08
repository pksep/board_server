-- The runner creates the index separately, outside a transaction.
DO $migration$
BEGIN
    IF current_setting('server_version_num')::integer >= 160000 THEN
        EXECUTE $definition$
            CREATE OR REPLACE FUNCTION public.activity_task_entity_id(value text)
            RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $fn$
            BEGIN
                IF pg_catalog.pg_input_is_valid(value, 'integer') THEN
                    RETURN value::integer;
                END IF;
                RETURN NULL;
            END;
            $fn$;
        $definition$;
    ELSE
        -- PostgreSQL 15 has no pg_input_is_valid. EXCEPTION creates a
        -- subtransaction, which cannot run in a parallel worker.
        EXECUTE $definition$
            CREATE OR REPLACE FUNCTION public.activity_task_entity_id(value text)
            RETURNS integer LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL UNSAFE AS $fn$
            BEGIN
                RETURN value::integer;
            EXCEPTION
                WHEN invalid_text_representation OR numeric_value_out_of_range THEN
                    RETURN NULL;
            END;
            $fn$;
        $definition$;
    END IF;
END;
$migration$;
