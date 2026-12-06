"""Verified MusicBrainz recordings and their source/ISRC aliases."""

import sqlalchemy as sa
from alembic import op

revision = "72a1bd6f34c0"
down_revision = "0c94ac5a38b1"
branch_labels = depends_on = None


def upgrade():
    op.create_table(
        "recordings",
        sa.Column("mbid", sa.String(36), primary_key=True),
        sa.Column("metadata_json", sa.JSON(), nullable=False),
        sa.Column("updated_at", sa.DateTime(), nullable=False),
    )
    op.create_table(
        "recording_sources",
        sa.Column("ref", sa.String(128), primary_key=True),
        sa.Column("mbid", sa.String(36), sa.ForeignKey("recordings.mbid", ondelete="CASCADE")),
        sa.Column("evidence", sa.String(16), nullable=False),
        sa.Column("evidence_isrc", sa.String(12)),
    )
    op.create_index("ix_recording_sources_mbid", "recording_sources", ["mbid"])
    op.create_table(
        "recording_isrcs",
        sa.Column("isrc", sa.String(12), primary_key=True),
        sa.Column("mbid", sa.String(36), sa.ForeignKey("recordings.mbid", ondelete="CASCADE"), primary_key=True),
    )
    op.create_index("ix_recording_isrcs_mbid", "recording_isrcs", ["mbid"])


def downgrade():
    op.drop_table("recording_isrcs")
    op.drop_table("recording_sources")
    op.drop_table("recordings")
