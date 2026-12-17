from alembic import context
from sqlalchemy import create_engine

with create_engine("postgresql+psycopg://").connect() as conn:
    context.configure(connection=conn, transactional_ddl=True)
    with context.begin_transaction():
        context.run_migrations()
