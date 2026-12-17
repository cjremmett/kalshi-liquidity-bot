"""Decision journal, exchange ledger and recovery checkpoints."""
from alembic import op

revision = "001"
down_revision = None


def upgrade():
    op.execute("""
    CREATE TABLE controls (mode text PRIMARY KEY, halted boolean NOT NULL DEFAULT false,
      reason text NOT NULL DEFAULT '', updated timestamptz NOT NULL DEFAULT now());
    INSERT INTO controls(mode) VALUES ('paper'),('live'),('benchmark');
    CREATE TABLE bot_sessions(id text PRIMARY KEY, mode text NOT NULL, version text NOT NULL,
      started timestamptz DEFAULT now(), ended timestamptz);
    CREATE TABLE config_revisions(id text PRIMARY KEY, body jsonb NOT NULL, created timestamptz DEFAULT now());
    CREATE TABLE state(mode text PRIMARY KEY, body jsonb NOT NULL, updated timestamptz DEFAULT now());
    CREATE TABLE evaluation_cycles(id text PRIMARY KEY, ts timestamptz NOT NULL DEFAULT now(),
      session_id text NOT NULL REFERENCES bot_sessions, config_id text NOT NULL REFERENCES config_revisions,
      inputs jsonb NOT NULL, plan jsonb NOT NULL, context jsonb NOT NULL, elapsed_ms bigint);
    CREATE INDEX cycles_ts ON evaluation_cycles(ts);
    CREATE TABLE journal(id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, ts timestamptz NOT NULL DEFAULT now(),
      mode text NOT NULL, cycle text, ticker text, kind text NOT NULL, data jsonb NOT NULL);
    CREATE INDEX journal_cycle ON journal(cycle);
    CREATE INDEX journal_history ON journal(mode, ticker, ts);
    CREATE INDEX journal_kind ON journal(kind, ts);
    CREATE TABLE archive_manifest(path text PRIMARY KEY, relation_name text NOT NULL, rows bigint NOT NULL,
      sha256 text NOT NULL, archived_at timestamptz DEFAULT now());
    CREATE VIEW market_evaluations AS
      SELECT id,ts,src->'market'->>'ticker' ticker,src,
      plan->'candidates'->((n-1)::integer) candidates,
      (plan->'chosen'->>((n-1)::integer))::integer choice
      FROM evaluation_cycles CROSS JOIN LATERAL
      jsonb_array_elements(inputs->'inputs') WITH ORDINALITY AS t(src,n);
    CREATE VIEW candidate_allocations AS SELECT id,ts,ticker,n-1=choice selected,candidate
      FROM market_evaluations CROSS JOIN LATERAL jsonb_array_elements(candidates) WITH ORDINALITY t(candidate,n);
    CREATE VIEW portfolio_allocations AS SELECT id,ts,ticker,candidates->choice allocation FROM market_evaluations;
    CREATE VIEW orderbook_snapshots AS SELECT id,ts,ticker,src->'book' book FROM market_evaluations;
    CREATE VIEW incentive_programs AS SELECT id,ts,ticker,jsonb_array_elements(src->'programs') program FROM market_evaluations;
    CREATE VIEW inventory_lots AS SELECT mode,key ticker,value->'lots' lots FROM state CROSS JOIN LATERAL jsonb_each(body->'inventory');
    """)
    for table, kind in VIEWS.items():
        op.execute(f"CREATE VIEW {table} AS SELECT * FROM journal WHERE kind='{kind}'")


VIEWS = dict(orders="intent", order_events="order", fills="fill", lot_disposals="disposal",
             exchange_requests="http", risk_events="risk", feed_events="feed", order_decisions="decision",
             reward_estimates="reward", reward_credits="credit")


def downgrade():
    for name in VIEWS:
        op.execute(f"DROP VIEW {name}")
    op.execute("DROP TABLE archive_manifest, journal, evaluation_cycles, state, config_revisions, bot_sessions, controls CASCADE")
