-- Poll discovery only: seek one conversation and page by descending identity.
CREATE INDEX fixture_group_polls_conversation_desc
 ON fixture_group_polls(conversation_id, id DESC);
