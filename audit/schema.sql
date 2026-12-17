CREATE INDEX idx_abt_apikey ON apiKeyBillingTeams(apiKeyId);

CREATE INDEX idx_ak_key ON apiKeys(key);

CREATE INDEX idx_akma_key ON api_key_model_access(api_key_id);

CREATE INDEX idx_audit_actor ON auditLog(actor);

CREATE INDEX idx_audit_prev_hash ON auditLog(prevHash);

CREATE INDEX idx_audit_ts ON auditLog(timestamp DESC);

CREATE INDEX idx_batches_created ON batches(created_at DESC);

CREATE INDEX idx_batches_input_file ON batches(input_file_id);

CREATE INDEX idx_batches_status ON batches(status);

CREATE INDEX idx_ca_mode ON compressionAnalytics(mode);

CREATE INDEX idx_ca_model ON compressionAnalytics(model);

CREATE INDEX idx_ca_provider ON compressionAnalytics(provider);

CREATE INDEX idx_ca_receipt ON compressionAnalytics(timestamp, actualPromptTokens, actualTotalTokens);

CREATE INDEX idx_ca_req ON compressionAnalytics(requestId);

CREATE INDEX idx_ca_saved ON compressionAnalytics(tokensSaved, timestamp);

CREATE INDEX idx_ca_stat_m ON compressionAnalytics(model, timestamp, tokensSaved, originalTokens, durationMs);

CREATE INDEX idx_ca_stat_p ON compressionAnalytics(provider, timestamp, tokensSaved, originalTokens, durationMs);

CREATE INDEX idx_ca_ts ON compressionAnalytics(timestamp DESC);

CREATE INDEX idx_combo_name ON combos(name);

CREATE INDEX idx_files_created ON files(created_at DESC);

CREATE INDEX idx_files_purpose ON files(purpose);

CREATE INDEX idx_ftr_provider_status ON freeTierRecovery(provider, status, resetAt);

CREATE INDEX idx_grl_ts ON guardrail_logs(created_at DESC);

CREATE UNIQUE INDEX idx_grp_scope ON guardrail_policies(tenant_id, scope, scope_id);

CREATE INDEX idx_kv_scope ON kv(scope);

CREATE INDEX idx_notif_at ON notifications(at DESC);

CREATE UNIQUE INDEX idx_notif_dedupe ON notifications(dedupeKey) WHERE dedupeKey IS NOT NULL AND dedupeKey != '';

CREATE INDEX idx_pc_priority ON providerConnections(provider, priority);

CREATE INDEX idx_pc_provider ON providerConnections(provider);

CREATE INDEX idx_pc_provider_active ON providerConnections(provider, isActive);

CREATE INDEX idx_plans_tenant ON plans(tenant_id);

CREATE INDEX idx_pn_type ON providerNodes(type);

CREATE INDEX idx_pp_active ON proxyPools(isActive);

CREATE INDEX idx_pp_status ON proxyPools(testStatus);

CREATE INDEX idx_rd_conn ON requestDetails(connectionId);

CREATE INDEX idx_rd_model ON requestDetails(model);

CREATE INDEX idx_rd_provider ON requestDetails(provider);

CREATE INDEX idx_rd_ts ON requestDetails(timestamp DESC);

CREATE INDEX idx_sce_model ON semanticCacheEntries(model);

CREATE INDEX idx_sce_stored ON semanticCacheEntries(storedAt);

CREATE INDEX idx_security_log_at ON securityLog(at DESC);

CREATE INDEX idx_security_log_severity ON securityLog(severity);

CREATE INDEX idx_teams_status ON teams(status);

CREATE INDEX idx_ts_expires ON thoughtSignatures(expiresAt);

CREATE INDEX idx_uh_analytics ON usageHistory(timestamp, provider, model, status, promptTokens, completionTokens, cost);

CREATE INDEX idx_uh_apikey_tok ON usageHistory(apiKey, id, promptTokens, completionTokens);

CREATE INDEX idx_uh_billing_team ON usageHistory(billingTeamId, timestamp);

CREATE INDEX idx_uh_clientkey_tok ON usageHistory(clientKey, id, promptTokens, completionTokens);

CREATE INDEX idx_uh_combo_ts ON usageHistory(comboName, timestamp);

CREATE INDEX idx_uh_conn ON usageHistory(connectionId);

CREATE INDEX idx_uh_model ON usageHistory(model);

CREATE INDEX idx_uh_prov_tok ON usageHistory(provider, id, promptTokens, completionTokens);

CREATE INDEX idx_uh_provider ON usageHistory(provider);

CREATE INDEX idx_uh_ts ON usageHistory(timestamp DESC);

CREATE INDEX idx_uh_ts_model ON usageHistory(timestamp DESC, model);

CREATE INDEX idx_uh_ts_prov ON usageHistory(timestamp DESC, provider);

CREATE INDEX idx_wes_provider ON webexecSessions(provider);

CREATE TABLE _meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

CREATE TABLE apiKeyBillingTeams (id TEXT PRIMARY KEY, apiKeyId TEXT NOT NULL, teamId TEXT NOT NULL, validFrom TEXT NOT NULL, validTo TEXT DEFAULT '');

CREATE TABLE apiKeys (id TEXT PRIMARY KEY, key TEXT UNIQUE NOT NULL, name TEXT, machineId TEXT, isActive INTEGER DEFAULT 1, createdAt TEXT NOT NULL, rateLimitRPM INTEGER DEFAULT 0, rateLimitTPM INTEGER DEFAULT 0, rateLimitConcurrency INTEGER DEFAULT 0, tokenQuota INTEGER DEFAULT 0, queueTimeoutMs INTEGER DEFAULT 0, keyHash TEXT DEFAULT '', lookupHash TEXT DEFAULT '', keyDisplay TEXT DEFAULT '', expiresAt TEXT DEFAULT '', lastUsedAt TEXT DEFAULT '', usedCount INTEGER DEFAULT 0, metadata TEXT DEFAULT '', quotaResetId INTEGER DEFAULT 0, planId TEXT DEFAULT '', limitMicros INTEGER DEFAULT 0, limitTokens INTEGER DEFAULT 0, budgetPeriod TEXT DEFAULT '', alertPct INTEGER DEFAULT 0, hardCutoff INTEGER DEFAULT 0, dailyCostLimit REAL DEFAULT 0, costSpent REAL DEFAULT 0, costDay TEXT DEFAULT '', ipWhitelist TEXT DEFAULT '', systemPrompt TEXT DEFAULT '', permissions TEXT DEFAULT '', requestLimit INTEGER DEFAULT 0, usedRequests INTEGER DEFAULT 0, requestResetInterval INTEGER DEFAULT 0, requestResetAt TEXT DEFAULT '', billingTeamId TEXT DEFAULT '', hiddenModels TEXT DEFAULT '', accessRestricted INTEGER DEFAULT 0, accessAllow TEXT);

CREATE TABLE api_key_model_access (api_key_id TEXT NOT NULL, model TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (api_key_id, model));

CREATE TABLE auditLog (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL, target TEXT DEFAULT '', beforeJSON TEXT DEFAULT '', afterJSON TEXT DEFAULT '', ip TEXT DEFAULT '', prevHash TEXT DEFAULT '', entryHash TEXT DEFAULT '');

CREATE TABLE batches (id TEXT PRIMARY KEY, input_file_id TEXT NOT NULL, endpoint TEXT NOT NULL, completion_window TEXT NOT NULL, status TEXT NOT NULL, output_file_id TEXT, error_file_id TEXT, created_at INTEGER NOT NULL, completed_at INTEGER, cancelled_at INTEGER, metadata TEXT);

CREATE TABLE combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL, budgetLimitMicros INTEGER DEFAULT 0, budgetPeriod TEXT DEFAULT '', matchRules TEXT DEFAULT '[]');

CREATE TABLE compressionAnalytics (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, mode TEXT NOT NULL, originalTokens INTEGER NOT NULL, compressedTokens INTEGER NOT NULL, tokensSaved INTEGER NOT NULL, durationMs INTEGER DEFAULT 0, requestId TEXT, actualPromptTokens INTEGER DEFAULT 0, actualCompletionTokens INTEGER DEFAULT 0, actualTotalTokens INTEGER DEFAULT 0, actualCacheReadTokens INTEGER DEFAULT 0, actualCacheWriteTokens INTEGER DEFAULT 0, estimatedUsdSaved REAL DEFAULT 0, skipReason TEXT);

CREATE TABLE dashboardTokens (id TEXT PRIMARY KEY, name TEXT NOT NULL, lookupHash TEXT UNIQUE NOT NULL, tokenHash TEXT NOT NULL, scope TEXT NOT NULL DEFAULT 'read', createdAt TEXT NOT NULL, lastUsedAt TEXT DEFAULT '', revokedAt TEXT DEFAULT '');

CREATE TABLE files (id TEXT PRIMARY KEY, filename TEXT NOT NULL, bytes INTEGER NOT NULL, purpose TEXT NOT NULL, created_at INTEGER NOT NULL, content BLOB NOT NULL);

CREATE TABLE freeProviderHealth (provider TEXT PRIMARY KEY, outcomes TEXT NOT NULL DEFAULT '[]', updatedAt TEXT NOT NULL DEFAULT '');

CREATE TABLE freeProviderRadar (provider TEXT PRIMARY KEY, radar TEXT NOT NULL DEFAULT '{}', updatedAt TEXT NOT NULL DEFAULT '');

CREATE TABLE freeTierBudget (provider TEXT PRIMARY KEY, monthlyQuota INTEGER NOT NULL DEFAULT 0, resetDay INTEGER NOT NULL DEFAULT 1, usedThisPeriod INTEGER NOT NULL DEFAULT 0, lastUpdated TEXT NOT NULL DEFAULT '');

CREATE TABLE freeTierRecovery (id INTEGER PRIMARY KEY AUTOINCREMENT, provider TEXT NOT NULL, model TEXT DEFAULT '', errorKind TEXT NOT NULL DEFAULT '', regime TEXT DEFAULT '', eventAt TEXT NOT NULL, resetAt TEXT DEFAULT '', attempts INTEGER NOT NULL DEFAULT 1, lastError TEXT DEFAULT '', status TEXT NOT NULL DEFAULT 'cooling', recoveredAt TEXT DEFAULT '');

CREATE TABLE guardrail_logs (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, request_id TEXT DEFAULT '', api_key_id TEXT DEFAULT '', provider TEXT DEFAULT '', model TEXT DEFAULT '', chain_id TEXT DEFAULT '', detector TEXT NOT NULL, direction TEXT NOT NULL, action TEXT NOT NULL, severity TEXT DEFAULT '', reason TEXT DEFAULT '', findings TEXT DEFAULT '[]', created_at TEXT NOT NULL);

CREATE TABLE guardrail_policies (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL DEFAULT 'default', scope TEXT NOT NULL, scope_id TEXT NOT NULL DEFAULT '', name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, config TEXT NOT NULL DEFAULT '{}', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));

CREATE TABLE notifications (id TEXT PRIMARY KEY, at TEXT NOT NULL, dedupeKey TEXT DEFAULT '', type TEXT NOT NULL, severity TEXT NOT NULL, title TEXT NOT NULL, body TEXT DEFAULT '', readAt TEXT DEFAULT '', ackAt TEXT DEFAULT '');

CREATE TABLE plans (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL DEFAULT 'default', name TEXT NOT NULL, description TEXT DEFAULT '', limit_micros INTEGER NOT NULL DEFAULT 0, limit_tokens INTEGER NOT NULL DEFAULT 0, rpm_limit INTEGER NOT NULL DEFAULT 0, tpm_limit INTEGER NOT NULL DEFAULT 0, concurrency_limit INTEGER NOT NULL DEFAULT 0, period TEXT NOT NULL DEFAULT 'monthly', alert_pct INTEGER NOT NULL DEFAULT 80, hard_cutoff INTEGER NOT NULL DEFAULT 1, allowed_models TEXT DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL, lastUsedAt TEXT, consecutiveUseCount INTEGER DEFAULT 0, disabledReason TEXT DEFAULT '', disabledAt TEXT DEFAULT '', secretWrappedDEK TEXT DEFAULT '', secretCiphertext TEXT DEFAULT '', tokenWrappedDEK TEXT DEFAULT '', tokenCiphertext TEXT DEFAULT '', refreshWrappedDEK TEXT DEFAULT '', refreshCiphertext TEXT DEFAULT '');

CREATE TABLE providerLedgerCarryover (providerId TEXT PRIMARY KEY, tokens INTEGER NOT NULL DEFAULT 0, updatedAt TEXT NOT NULL);

CREATE TABLE providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL, rpmLimit INTEGER DEFAULT 0, tpmLimit INTEGER DEFAULT 0, concurrencyLimit INTEGER DEFAULT 0, tokenQuota INTEGER DEFAULT 0, queueTimeoutMs INTEGER DEFAULT 0, quotaResetId INTEGER DEFAULT 0, contractExpiresAt TEXT DEFAULT '');

CREATE TABLE proxyPools (id TEXT PRIMARY KEY, isActive INTEGER DEFAULT 1, testStatus TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);

CREATE TABLE requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);

CREATE TABLE securityLog (id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, type TEXT NOT NULL, severity TEXT NOT NULL, ip TEXT NOT NULL, actor TEXT DEFAULT '', method TEXT DEFAULT '', path TEXT DEFAULT '', status INTEGER DEFAULT 0, detail TEXT DEFAULT '', userAgent TEXT DEFAULT '');

CREATE TABLE semanticCacheEntries (key TEXT PRIMARY KEY, model TEXT NOT NULL, responseBody BLOB NOT NULL, contentType TEXT, storedAt TEXT NOT NULL, hitCount INTEGER DEFAULT 0, tokensSaved INTEGER DEFAULT 0);

CREATE TABLE settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);

CREATE TABLE settingsHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, oldValue TEXT NOT NULL DEFAULT '', newValue TEXT NOT NULL DEFAULT '', source TEXT NOT NULL DEFAULT '', at TEXT NOT NULL);

CREATE TABLE sqlite_sequence(name,seq);

CREATE TABLE teams (id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT DEFAULT '', status TEXT NOT NULL DEFAULT 'active', max_budget_usd REAL DEFAULT 0, budget_duration TEXT DEFAULT '', budget_reset_at TEXT DEFAULT '', archived_at TEXT DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);

CREATE TABLE thoughtSignatures (key TEXT PRIMARY KEY, signature TEXT NOT NULL, family TEXT NOT NULL DEFAULT '', expiresAt TEXT NOT NULL, updatedAt TEXT NOT NULL);

CREATE TABLE upstream_leases (
		scope      TEXT NOT NULL,
		key        TEXT NOT NULL,
		value      TEXT NOT NULL,
		expires_at TEXT NOT NULL,
		updated_at TEXT NOT NULL,
		PRIMARY KEY (scope, key)
	);

CREATE TABLE usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);

CREATE TABLE usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT, clientKey TEXT DEFAULT '', comboName TEXT DEFAULT '', billingTeamId TEXT DEFAULT '');

CREATE TABLE usageLedgerCarryover (keyId TEXT PRIMARY KEY, tokens INTEGER NOT NULL DEFAULT 0, updatedAt TEXT NOT NULL);

CREATE TABLE webexecSessions (provider TEXT NOT NULL, accountID TEXT NOT NULL, sessionData TEXT NOT NULL, createdAt TEXT NOT NULL, lastValidated TEXT DEFAULT '', PRIMARY KEY (provider, accountID));

CREATE TABLE webhookTargets (id TEXT PRIMARY KEY, type TEXT NOT NULL, url TEXT NOT NULL, enabled INTEGER DEFAULT 1, filterEvents TEXT DEFAULT '*', createdAt TEXT NOT NULL);

