"""Optional attribution for explicitly reported recommendation events."""

from alembic import op
import sqlalchemy as sa

revision = "9c62f8b741ae"
down_revision = "72a1bd6f34c0"
branch_labels = depends_on = None

TOKEN_COLUMNS = ("request_id", "offer_id", "item_id", "session_id", "preset_id", "ranker_version", "model_version")


def upgrade():
    for name in TOKEN_COLUMNS:
        op.add_column("play_events", sa.Column(name, sa.String(64)))
    op.add_column("play_events", sa.Column("preset_revision", sa.Integer()))
    op.add_column("play_events", sa.Column("recommendation_source", sa.String(32)))
    op.add_column("play_events", sa.Column("end_reason", sa.String(32)))
    op.add_column("play_events", sa.Column("recording_mbid", sa.String(36)))
    op.create_index("ix_play_events_user_offer_item", "play_events", ["user_id", "offer_id", "item_id"],
                    sqlite_where=sa.text("offer_id IS NOT NULL"))


def downgrade():
    op.drop_index("ix_play_events_user_offer_item", "play_events")
    for name in (*TOKEN_COLUMNS, "preset_revision", "recommendation_source", "end_reason", "recording_mbid"):
        op.drop_column("play_events", name)
