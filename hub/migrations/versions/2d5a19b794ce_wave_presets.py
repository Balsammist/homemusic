"""Account-scoped recommendation presets."""

import sqlalchemy as sa
from alembic import op

revision = "2d5a19b794ce"
down_revision = "0e84c67f20a5"
branch_labels = None
depends_on = None


def upgrade():
    op.create_table(
        "wave_presets",
        sa.Column("user_id", sa.Integer(), sa.ForeignKey("users.id", ondelete="CASCADE"), primary_key=True),
        sa.Column("id", sa.String(32), primary_key=True),
        sa.Column("revision", sa.Integer(), nullable=False),
        sa.Column("name", sa.String(80), nullable=False),
        sa.Column("options", sa.JSON(), nullable=False),
    )


def downgrade():
    op.drop_table("wave_presets")
