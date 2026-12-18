"""Account preferences for torrent downloads."""

from alembic import op
import sqlalchemy as sa

revision = "0e84c67f20a5"
down_revision = "9c62f8b741ae"
branch_labels = depends_on = None


def upgrade():
    op.add_column("users", sa.Column("torrent_preferences", sa.JSON()))


def downgrade():
    op.drop_column("users", "torrent_preferences")
