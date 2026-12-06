"""Keep the recommendation reset separate from the listening journal."""

import sqlalchemy as sa
from alembic import op

revision = "2d9c4a71e85f"
down_revision = "a3c8e5f17b92"
branch_labels = depends_on = None


def upgrade():
    op.add_column("users", sa.Column("recommendations_since", sa.DateTime(), nullable=True))


def downgrade():
    op.drop_column("users", "recommendations_since")
