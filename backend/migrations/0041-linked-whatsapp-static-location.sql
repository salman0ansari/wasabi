-- A stationary pin from a scoped ordinary linked message. No address, URL,
-- thumbnail, motion, live window or map/search integration.
CREATE TABLE whatsapp_received_locations (
    message_id INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES whatsapp_text_routes(conversation_id),
    latitude_e5 INTEGER NOT NULL CHECK(latitude_e5 BETWEEN -9000000 AND 9000000),
    longitude_e5 INTEGER NOT NULL CHECK(longitude_e5 BETWEEN -18000000 AND 18000000),
    FOREIGN KEY(conversation_id,message_id) REFERENCES messages(conversation_id,id)
) STRICT;
