"""Keep bounded immutable recommendation features for local replay."""

import sqlalchemy as sa
from alembic import op

revision = "5be89c0e42fa"
down_revision = "245bcf0af815"
branch_labels = depends_on = None


def upgrade():
    op.create_table(
        "recommendation_offer_snapshots",
        sa.Column("user_id", sa.Integer(), sa.ForeignKey("users.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("offer_id", sa.String(64), primary_key=True),
        sa.Column("request_id", sa.String(64), nullable=False),
        sa.Column("session_id", sa.String(64), nullable=False),
        sa.Column("offered_at", sa.DateTime(), nullable=False),
        sa.Column("policy_version", sa.String(64), nullable=False),
        sa.Column("strict_filter", sa.Boolean(), nullable=False),
        sa.Column("feature_schema", sa.String(64), nullable=False),
        sa.Column("candidates", sa.JSON(), nullable=False),
    )
    op.create_index("ix_offer_snapshots_user_time", "recommendation_offer_snapshots", ["user_id", "offered_at", "offer_id"])
    op.create_index("ix_offer_snapshots_time", "recommendation_offer_snapshots", ["offered_at"])


def downgrade():
    op.drop_table("recommendation_offer_snapshots")
