CREATE TABLE board_planning_outbox (
    pending boolean PRIMARY KEY DEFAULT true CHECK (pending),
    revision bigint NOT NULL
);
