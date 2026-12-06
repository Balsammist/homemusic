"""Account-scoped vocal-language corrections."""

import sqlalchemy as sa
from alembic import op

revision = "0c94ac5a38b1"
down_revision = "a3c8e5f17b92"
branch_labels = depends_on = None


def upgrade():
    op.create_table(
        "vocal_language_overrides",
        sa.Column("user_id", sa.Integer(), sa.ForeignKey("users.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("ref", sa.String(128), primary_key=True),
        sa.Column("status", sa.String(16), nullable=False),
        sa.Column("languages", sa.JSON(), nullable=False),
        sa.Column("updated_at", sa.DateTime(), nullable=False),
    )
    op.add_column("tracks", sa.Column("vocal_language_tags", sa.JSON()))


def downgrade():
    op.drop_column("tracks", "vocal_language_tags")
    op.drop_table("vocal_language_overrides")
