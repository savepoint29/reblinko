-- Scoped per-account plugin document storage (ADR 0035).
CREATE TABLE IF NOT EXISTS plugin_documents (
    account_id INTEGER NOT NULL REFERENCES "accounts"("id") ON DELETE CASCADE,
    plugin_id TEXT NOT NULL,
    doc_key TEXT NOT NULL,
    content JSONB NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (account_id, plugin_id, doc_key)
);

CREATE INDEX IF NOT EXISTS plugin_documents_account_plugin_idx
    ON plugin_documents (account_id, plugin_id);
