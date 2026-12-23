CREATE TABLE cuenv_infrastructure_locks (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            lock_identifier TEXT NOT NULL,
            holder TEXT NOT NULL,
            acquired_at TEXT NOT NULL,
            PRIMARY KEY (module_path, project, environment)
        ) WITHOUT ROWID;
CREATE TABLE cuenv_infrastructure_migrations (version INTEGER NOT NULL);
INSERT INTO cuenv_infrastructure_migrations VALUES (2);
CREATE TABLE cuenv_infrastructure_owners (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            instance TEXT NOT NULL,
            claimed_at TEXT NOT NULL,
            PRIMARY KEY (module_path, project, environment)
        ) WITHOUT ROWID;
CREATE TABLE cuenv_infrastructure_pending_migration (
            version INTEGER NOT NULL PRIMARY KEY,
            expires_at INTEGER NOT NULL
        );
CREATE TABLE cuenv_infrastructure_resources (
            module_path TEXT NOT NULL,
            project TEXT NOT NULL,
            environment TEXT NOT NULL,
            resource_type TEXT NOT NULL,
            resource_name TEXT NOT NULL,
            provider TEXT NOT NULL,
            provider_source TEXT NOT NULL,
            schema_version INTEGER NOT NULL,
            resource_state_json TEXT NOT NULL,
            private BLOB,
            dependencies_json TEXT NOT NULL DEFAULT '[]',
            tainted INTEGER NOT NULL DEFAULT 0,
            identity_json TEXT,
            serial INTEGER NOT NULL DEFAULT 1,
            generation TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL, sensitive_attributes TEXT NOT NULL DEFAULT '[]',
            PRIMARY KEY (module_path, project, environment, resource_type, resource_name)
        ) WITHOUT ROWID;
INSERT INTO cuenv_infrastructure_resources VALUES ('example.com/d1', 'web', '', 'random_pet', 'alpha', 'random', 'registry.terraform.io/hashicorp/random', 3, '{"id":"alpha","length":2}', X'00FF10', '["other"]', 1, '{"id":"alpha"}', 1, 'ecf018b2-9782-4b89-81ee-98aaf5dd2f2a', '2026-12-23T11:28:34.197637326+00:00', '2026-12-23T11:28:34.197637326+00:00', '["id"]');
INSERT INTO cuenv_infrastructure_resources VALUES ('example.com/d1', 'web', '', 'random_pet', 'beta', 'random', 'registry.terraform.io/hashicorp/random', 3, '{"id":"beta","length":2}', X'00FF10', '["other"]', 1, '{"id":"beta"}', 1, 'b71692f3-4487-4b50-ada5-e8fbf499756c', '2026-12-23T11:28:34.198316122+00:00', '2026-12-23T11:28:34.198316122+00:00', '["id"]');
