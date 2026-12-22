CREATE TABLE IF NOT EXISTS experiment_workers(
    worker TEXT PRIMARY KEY, project TEXT NOT NULL, registration TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS experiment_attempts(
    id TEXT PRIMARY KEY, card TEXT NOT NULL, effect_key TEXT NOT NULL,
    worker TEXT NOT NULL, actor TEXT NOT NULL, job TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('started','unknown','recovering','completed','cancelled')),
    heartbeat INTEGER NOT NULL, generation INTEGER NOT NULL DEFAULT 0,
    cancel INTEGER NOT NULL DEFAULT 0,
    charge INTEGER NOT NULL CHECK(charge>=0), result TEXT,
    UNIQUE(card,effect_key)
);
CREATE UNIQUE INDEX IF NOT EXISTS experiment_gpu_lease
    ON experiment_attempts(worker) WHERE state IN ('started','unknown','recovering');
CREATE UNIQUE INDEX IF NOT EXISTS experiment_card_lease
    ON experiment_attempts(card) WHERE state IN ('started','unknown','recovering');
-- Keep the original task and the reservation after an uncertain provider call.
CREATE TABLE IF NOT EXISTS experiment_agents(
    id TEXT PRIMARY KEY, card TEXT NOT NULL, variant TEXT NOT NULL,
    actor TEXT NOT NULL, worker TEXT NOT NULL, spec TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('approved','running','unknown','completed','cancelled','failed')),
    charge INTEGER NOT NULL CHECK(charge>=0), turns INTEGER NOT NULL DEFAULT 0,
    heartbeat INTEGER NOT NULL, cancel INTEGER NOT NULL DEFAULT 0, result TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS experiment_variant_agent
    ON experiment_agents(card,variant) WHERE state IN ('approved','running','unknown');
CREATE INDEX IF NOT EXISTS experiment_agent_budget ON experiment_agents(card);
