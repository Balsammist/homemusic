"""Persist independent Personal Mix series and published snapshots."""

import sqlalchemy as sa
from alembic import op

revision = "245bcf0af815"
down_revision = "2d5a19b794ce"
branch_labels = depends_on = None


def upgrade():
    op.create_table(
        "personal_mix_series",
        sa.Column("id", sa.String(32), primary_key=True),
        sa.Column("user_id", sa.Integer(), sa.ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        sa.Column("custom_title", sa.String(256)),
        sa.Column("anchors", sa.JSON(), nullable=False),
        sa.Column("updated_at", sa.DateTime(), nullable=False),
    )
    op.create_index("ix_personal_mix_series_user_id", "personal_mix_series", ["user_id"])
    op.create_table(
        "personal_mix_snapshots",
        sa.Column("id", sa.Integer(), primary_key=True),
        sa.Column("user_id", sa.Integer(), sa.ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        sa.Column("period", sa.Date(), nullable=False),
        sa.Column("job_id", sa.Integer(), unique=True, nullable=False),
        sa.Column("basis", sa.String(16), nullable=False),
        sa.Column("created_at", sa.DateTime(), nullable=False),
    )
    op.create_index("ix_personal_mix_snapshot_user_period", "personal_mix_snapshots", ["user_id", "period", "id"])
    # SQLite can add nullable inline references without copying historical mixes and their inbound references.
    op.execute("ALTER TABLE mixes ADD COLUMN personal_snapshot_id INTEGER "
               "REFERENCES personal_mix_snapshots(id) ON DELETE CASCADE")
    op.execute("ALTER TABLE mixes ADD COLUMN personal_series_id VARCHAR(32) REFERENCES personal_mix_series(id)")
    op.create_index("ix_mixes_personal_snapshot_id", "mixes", ["personal_snapshot_id"])
    op.execute("CREATE UNIQUE INDEX ix_jobs_active_personal_mix_user ON jobs "
               "(json_extract(payload_json, '$.user_id')) WHERE kind = 'personal_mix_build' "
               "AND status IN ('queued', 'running')")


def downgrade():
    op.drop_index("ix_jobs_active_personal_mix_user", table_name="jobs")
    op.execute("DELETE FROM mix_items WHERE mix_id IN (SELECT id FROM mixes WHERE personal_snapshot_id IS NOT NULL)")
    op.execute("DELETE FROM mixes WHERE personal_snapshot_id IS NOT NULL")
    op.drop_index("ix_mixes_personal_snapshot_id", table_name="mixes")
    op.execute("ALTER TABLE mixes DROP COLUMN personal_series_id")
    op.execute("ALTER TABLE mixes DROP COLUMN personal_snapshot_id")
    op.drop_table("personal_mix_snapshots")
    op.drop_table("personal_mix_series")
