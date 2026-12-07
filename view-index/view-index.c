#define USE_THE_REPOSITORY_VARIABLE
#include "git-compat-util.h"

#include <inttypes.h>
#include <sqlite3.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/file.h>
#include <unistd.h>

#include "abspath.h"
#include "commit.h"
#include "config.h"
#include "diff.h"
#include "diffcore.h"
#include "hash.h"
#include "hex.h"
#include "object.h"
#include "path.h"
#include "progress.h"
#include "refs.h"
#include "repository.h"
#include "setup.h"
#include "strbuf.h"
#include "strmap.h"
#include "trace.h"
#include "version.h"

static bool debug = false;
static bool show_progress = false;

#define dbg(FMT, ...)                                                          \
	do {                                                                   \
		if (debug) {                                                   \
			fprintf(stderr, "[debug] %-4d " FMT "\n",              \
				__LINE__ __VA_OPT__(, ) __VA_ARGS__);          \
		}                                                              \
	} while (0)

#define err(FMT, ...)                                                          \
	do {                                                                   \
		fprintf(stderr,                                                \
			"error: " FMT "\n" __VA_OPT__(, ) __VA_ARGS__);        \
		exit(EXIT_FAILURE);                                            \
	} while (0)

// avoid clashing with git's start_progress().
static struct progress *
progress_start(const char *msg, uint64_t total)
{
	return show_progress
		   ? start_delayed_progress(the_repository, msg, total)
		   : NULL;
}

char *
gitdir_from_path(const char *path)
{
	struct strbuf suspect = STRBUF_INIT;
	const char *gitdir = NULL;
	char *result = NULL;

	if (!path || !*path)
		return NULL;

	strbuf_addstr(&suspect, path);
	strbuf_strip_suffix(&suspect, "/");

	gitdir = resolve_gitdir(suspect.buf);

	if (!gitdir) {
		strbuf_addstr(&suspect, "/.git");
		gitdir = resolve_gitdir(suspect.buf);
	}

	if (gitdir)
		result = xstrdup(gitdir);

	strbuf_release(&suspect);
	return result;
}

char *
name_from_path(const char *path)
{
	struct strbuf buf = STRBUF_INIT;
	const char *base, *slash;
	char *name = NULL;

	if (!path || !*path)
		return NULL;

	strbuf_addstr(&buf, path);

	strbuf_strip_suffix(&buf, "/");
	strbuf_strip_suffix(&buf, "/.git");
	strbuf_strip_suffix(&buf, ".git");

	slash = strrchr(buf.buf, '/');
	base = slash ? slash + 1 : buf.buf;

	if (*base)
		name = xstrdup(base);

	strbuf_release(&buf);
	return name;
}

#define SQL(...) #__VA_ARGS__

// The first PATH_HASH_LEN bytes of SHA-256 of the path.
// Must match CHECK (length(hash) = 16) in init.sql.
#define PATH_HASH_LEN 16

enum {
	STMT_INSERT_REPOSITORY,
	STMT_GET_REPOSITORY_BY_PATH,
	STMT_GET_REPOSITORY_BY_NAME,
	STMT_DELETE_REPOSITORY,
	STMT_LIST_REPOSITORIES,
	STMT_UPDATE_PUBLISHED,

	STMT_DISCARD_ANCESTORS,
	STMT_DISCARD_CHANGES,
	STMT_DISCARD_COMMITS,

	STMT_GET_COMMIT_ID,
	STMT_INSERT_COMMIT,

	STMT_GET_PATH_ID,
	STMT_INSERT_PATH,

	STMT_INSERT_CHANGE,

	STMT_UPSERT_REF,
	STMT_UPDATE_REFS_DIRTY,
	STMT_DELETE_DIRTY_REFS,

	STMT_BACKFILL_LIST_PATHS,
	STMT_BACKFILL_PATH_COMMITS,
	STMT_BACKFILL_UPDATE_CHANGE,
	STMT_BACKFILL_LOAD_COMMITS,
	STMT_UPDATE_FIRST_DEPTH,

	STMT_STATUS_COMMIT_COUNT,
	STMT_STATUS_CHANGE_COUNT,
	STMT_STATUS_REF_COUNTS,

	// keep COUNT the last
	STMT_COUNT
};

// clang-format off
const char *texts[STMT_COUNT] = {
	[STMT_INSERT_REPOSITORY] = SQL(
		INSERT INTO repositories
		(      repository_name
		     , repository_path
		     , repository_head
		)
		VALUES
		    (?1, ?2, ?3);
	),
	[STMT_GET_REPOSITORY_BY_PATH] = SQL(
		SELECT repository_id
		     , repository_name
		  FROM repositories
		 WHERE repository_path = ?1
		 LIMIT 1;
	),
	[STMT_GET_REPOSITORY_BY_NAME] = SQL(
		SELECT repository_id
		     , repository_path
		     , published_commit_id
		     , synced_at
		  FROM repositories
		 WHERE repository_name = ?1
		 LIMIT 1;
	),
	[STMT_DELETE_REPOSITORY] = SQL(
		DELETE FROM repositories
		 WHERE repository_name = ?1;
	),
	[STMT_LIST_REPOSITORIES] = SQL(
		SELECT repository_name
		     , repository_path
		  FROM repositories
		 ORDER BY repository_name;
	),
	[STMT_UPDATE_PUBLISHED] = SQL(
		UPDATE repositories
		   SET published_commit_id = ?2
		     , synced_at = ?3
		 WHERE repository_id = ?1;
	),
	// Why a + before repository_id?
	[STMT_DISCARD_ANCESTORS] = SQL(
		DELETE FROM ancestors
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE commit_id > ?2
		          AND +repository_id = ?1
		       );
	),
	[STMT_DISCARD_CHANGES] = SQL(
		DELETE FROM changes
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE commit_id > ?2
		          AND +repository_id = ?1
		       );
	),
	[STMT_DISCARD_COMMITS] = SQL(
		DELETE FROM commits
		 WHERE commit_id > ?2
		   AND +repository_id = ?1;
	),
	[STMT_GET_COMMIT_ID] = SQL(
		SELECT commit_id
		  FROM commits
		 WHERE repository_id = ?1
		   AND commit_hash = ?2
		 LIMIT 1;
	),
	[STMT_INSERT_COMMIT] = SQL(
		INSERT INTO commits
		(      commit_hash
		     , parent_hash
		     , repository_id
		)
		VALUES
		    (?1, ?2, ?3);
	),
	[STMT_GET_PATH_ID] = SQL(
		SELECT path_id
		  FROM paths
		 WHERE hash = ?1
		 LIMIT 1;
	),
	[STMT_INSERT_PATH] = SQL(
		INSERT INTO paths(hash)
		VALUES
		    (?1);
	),
	[STMT_INSERT_CHANGE] = SQL(
		INSERT INTO changes
		(      commit_id
		     , path_id
		     , repository_id
		)
		VALUES
		    (?1, ?2, ?3);
	),
	[STMT_UPSERT_REF] = SQL(
		INSERT INTO refs
		(      full_name
		     , show_name
		     , commit_id
		     , ref_time
		     , ref_type
		     , is_dirty // always NULL here
		     , repository_id
		)
		VALUES
		    (?1, ?2, ?3, ?4, ?5, NULL, ?6)
		ON CONFLICT(repository_id, full_name)
		    DO UPDATE SET
		      show_name = excluded.show_name
		    , commit_id = excluded.commit_id
		    , ref_time = excluded.ref_time
		    , ref_type = excluded.ref_type
		    , is_dirty = NULL;
	),
	[STMT_UPDATE_REFS_DIRTY] = SQL(
		UPDATE refs
		   SET is_dirty = 1
		 WHERE repository_id = ?1;
	),
	[STMT_DELETE_DIRTY_REFS] = SQL(
		DELETE FROM refs
		 WHERE repository_id = ?1
		   AND is_dirty IS NOT NULL;
	),
	// There is no path_id to seek on here, so drive from commits.
	// Filtering changes.repository_id alone scans the whole path index.
	[STMT_BACKFILL_LIST_PATHS] = SQL(
		SELECT DISTINCT cg.path_id
		  FROM changes AS cg
		  JOIN commits AS c
		    ON c.commit_id = cg.commit_id
		 WHERE c.repository_id = ?1
		   AND cg.last_commit_id IS NULL;
	),
	[STMT_BACKFILL_PATH_COMMITS] = SQL(
		SELECT cg.commit_id
		     , cg.last_commit_id IS NULL AS need_update
		  FROM changes AS cg
		 WHERE cg.path_id = ?1
		   AND cg.repository_id = ?2;
	),
	[STMT_BACKFILL_UPDATE_CHANGE] = SQL(
		UPDATE changes
		   SET last_commit_id = ?1
		     , first_depth    = ?4
		 WHERE commit_id = ?2
		   AND path_id = ?3;
	),
	[STMT_BACKFILL_LOAD_COMMITS] = SQL(
		SELECT c.commit_id
		     , p.commit_id AS parent_id
		     , c.first_depth
		  FROM commits AS c
		  LEFT JOIN commits AS p
		    ON c.repository_id = p.repository_id
		   AND c.parent_hash = p.commit_hash
		 WHERE c.repository_id = ?1
		 ORDER BY c.commit_id;
	),
	[STMT_UPDATE_FIRST_DEPTH] = SQL(
		UPDATE commits
		   SET first_depth = ?1
		 WHERE commit_id = ?2;
	),
	[STMT_STATUS_COMMIT_COUNT] = SQL(
		SELECT COUNT(*)
		  FROM commits
		 WHERE repository_id = ?1;
	),
	[STMT_STATUS_CHANGE_COUNT] = SQL(
		SELECT COUNT(*)
		  FROM changes AS cg
		  JOIN commits AS c
		    ON c.commit_id = cg.commit_id
		 WHERE c.repository_id = ?1;
	),
	[STMT_STATUS_REF_COUNTS] = SQL(
		SELECT ref_type
		     , COUNT(*)
		  FROM refs
		 WHERE repository_id = ?1
		 GROUP BY ref_type;
	),
};
// clang-format on

static sqlite3 *conn = NULL;
static sqlite3_stmt *stmts[STMT_COUNT];

static struct strmap path_map;

static int
db_step(sqlite3_stmt *stmt)
{
	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_ROW && rc != SQLITE_DONE)
		err("database query failed: %s", sqlite3_errmsg(conn));
	return rc;
}

// Test-only hooks, compiled in with meson -Dtest_hooks=true.
enum test_phase {
	TEST_NONE,
	TEST_WALK,     // walk committed, backfill not started
	TEST_BACKFILL, // depths committed, path links pending
	TEST_PUBLISH,  // refs and watermark written, before COMMIT
	TEST_ADD,      // repository registered
	TEST_PHASE_COUNT
};

#ifdef VIEW_INDEX_TEST
static const char *const test_phase_names[TEST_PHASE_COUNT] = {
    [TEST_WALK] = "walk",
    [TEST_BACKFILL] = "backfill",
    [TEST_PUBLISH] = "publish",
    [TEST_ADD] = "add",
};

static struct {
	enum test_phase crash_phase;
	enum test_phase pause_phase;
	char *pause_file;  // DB.paused
	long crash_commit; // 0: off
	size_t batch;
	long commits;
	bool paused;
} test;

static enum test_phase
test_parse_phase(const char *s)
{
	for (enum test_phase p = TEST_NONE + 1; p < TEST_PHASE_COUNT; p++)
		if (!strcmp(s, test_phase_names[p]))
			return p;
	return TEST_NONE;
}

static long
test_parse_number(const char *s)
{
	char *end;
	if (!isdigit((unsigned char)*s))
		return -1;
	errno = 0;
	long n = strtol(s, &end, 10);
	return *end || errno ? -1 : n;
}

static int
test_wal_hook(void *arg, sqlite3 *db, const char *name, int frames)
{
	if (++test.commits == test.crash_commit)
		raise(SIGKILL);

	// Keeps the default autocheckpoint this hook replaces.
	(void)arg;
	if (frames >= 1000)
		sqlite3_wal_checkpoint(db, name);
	return SQLITE_OK;
}

static void
test_init(sqlite3 *db, const char *path)
{
	const char *batch = getenv("VIEW_INDEX_TEST_BATCH");
	const char *crash = getenv("VIEW_INDEX_TEST_CRASH");
	const char *pause = getenv("VIEW_INDEX_TEST_PAUSE");

	long n = batch ? test_parse_number(batch) : 8;
	if (n < 1 || n > 1024)
		err("invalid VIEW_INDEX_TEST_BATCH: '%s'", batch);
	test.batch = n;

	// A phase name or a WAL commit number (0: off).
	if (crash) {
		test.crash_phase = test_parse_phase(crash);
		test.crash_commit = test_parse_number(crash);
		if (!test.crash_phase && test.crash_commit < 0)
			err("invalid VIEW_INDEX_TEST_CRASH: '%s'", crash);
	}

	if (pause) {
		test.pause_phase = test_parse_phase(pause);
		if (!test.pause_phase)
			err("invalid VIEW_INDEX_TEST_PAUSE: '%s'", pause);
		test.pause_file = xstrfmt("%s.paused", path);
	}

	sqlite3_wal_hook(db, test_wal_hook, NULL);
}

static void
test_pause(void)
{
	// O_EXCL: never reuse a stale DB.paused from a killed run.
	int fd = open(test.pause_file, O_CREAT | O_EXCL | O_WRONLY, 0600);
	if (fd < 0)
		err("cannot create %s", test.pause_file);
	close(fd);
	for (int i = 0; access(test.pause_file, F_OK) == 0; i++) {
		if (i >= 3000)
			err("timed out waiting for %s to be removed",
			    test.pause_file);
		usleep(10000);
	}
}

static void
test_phase(enum test_phase phase)
{
	if (phase == test.crash_phase)
		raise(SIGKILL);
	if (phase == test.pause_phase && !test.paused) {
		test.paused = true;
		test_pause();
	}
}

static void
test_finish(void)
{
	if (test.crash_phase)
		err("test phase '%s' was never reached (VIEW_INDEX_TEST_CRASH)",
		    test_phase_names[test.crash_phase]);
	if (test.pause_phase && !test.paused)
		err("test phase '%s' was never reached (VIEW_INDEX_TEST_PAUSE)",
		    test_phase_names[test.pause_phase]);
}

#define DB_BATCH_SIZE test.batch
#else
#define test_init(db, path) ((void)(db), (void)(path))
#define test_phase(phase) ((void)(phase))
#define test_finish() ((void)0)
#endif

static sqlite3 *
db_open(const char *path)
{
	sqlite3 *db = NULL;

	dbg("opening database: %s", path);

	int rc = sqlite3_open_v2(
	    path, &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, NULL);
	if (rc != SQLITE_OK)
		err("cannot open database '%s': %s", path, sqlite3_errmsg(db));

	dbg("database opened, initializing schema");

	test_init(db, path);

	const char schema[] = {
#embed "init.sql"
	    , '\0'};

	char *errmsg = NULL;
	rc = sqlite3_exec(db, schema, NULL, NULL, &errmsg);
	if (rc != SQLITE_OK)
		err("cannot initialize database '%s': %s", path,
		    errmsg ? errmsg : sqlite3_errmsg(db));

	dbg("schema initialized, preparing %d statements", STMT_COUNT);

	for (int i = 0; i < STMT_COUNT; i++) {
		rc = sqlite3_prepare_v2(db, texts[i], -1, &stmts[i], NULL);
		if (rc != SQLITE_OK)
			err("cannot prepare statement %2d: %s", i,
			    sqlite3_errmsg(db));
	}

	dbg("database ready");
	return db;
}

static void
db_close(void)
{
	if (conn == NULL) {
		dbg("database already closed");
		return;
	}

	for (int i = 0; i < STMT_COUNT; i++) {
		sqlite3_finalize(stmts[i]);
	}

	// Copy the WAL back and truncate it. Readers that are still active
	// make this return SQLITE_BUSY; the next sync tries again.
	int rc = sqlite3_wal_checkpoint_v2(
	    conn, NULL, SQLITE_CHECKPOINT_TRUNCATE, NULL, NULL);
	if (rc != SQLITE_OK)
		dbg("wal checkpoint skipped: %s", sqlite3_errmsg(conn));

	sqlite3_close(conn);
	conn = NULL;

	dbg("database closed");
}

static void
db_exec(const char *sql)
{
	char *errmsg = NULL;
	int rc;

	if (conn == NULL)
		err("database connection is not open");

	rc = sqlite3_exec(conn, sql, NULL, NULL, &errmsg);

	if (rc != SQLITE_OK)
		err("sql execution failed: %s",
		    errmsg ? errmsg : sqlite3_errmsg(conn));
}

#ifndef DB_BATCH_SIZE
#define DB_BATCH_SIZE 1024
#endif

static size_t db_batch_count = 0;

static void
db_batch_begin(void)
{
	if (db_batch_count == 0)
		db_exec("BEGIN TRANSACTION");
}

static void
db_batch_check(void)
{
	db_batch_count++;
	if (db_batch_count >= DB_BATCH_SIZE) {
		db_exec("COMMIT");
		db_batch_count = 0;
	}
}

static void
db_batch_flush(void)
{
	if (db_batch_count != 0) {
		db_exec("COMMIT");
		db_batch_count = 0;
	}
}

// Writers serialize for the whole run: a concurrent sync would discard
// unpublished rows. The kernel drops the lock when the process exits.
static int lock_fd = -1;

static void
lock_database(const char *database)
{
	struct strbuf path = STRBUF_INIT;
	strbuf_addf(&path, "%s.lock", database);

	lock_fd = open(path.buf, O_RDWR | O_CREAT | O_CLOEXEC, 0666);
	if (lock_fd < 0)
		err("cannot open lock file '%s': %s", path.buf,
		    strerror(errno));

	if (flock(lock_fd, LOCK_EX | LOCK_NB) < 0) {
		if (errno != EWOULDBLOCK)
			err("cannot lock '%s': %s", path.buf, strerror(errno));
		fprintf(stderr, "waiting for another view-index (%s)\n",
			path.buf);
		if (flock(lock_fd, LOCK_EX) < 0)
			err("cannot lock '%s': %s", path.buf, strerror(errno));
	}

	dbg("locked %s", path.buf);
	strbuf_release(&path);
}

static void
unlock_database(void)
{
	if (lock_fd < 0)
		return;
	close(lock_fd);
	lock_fd = -1;
}

static void
print_usage(FILE *stream, const char *prog)
{
	fprintf(
	    stream,
	    "Usage: %s [-t DATABASE] [OPTIONS] [NAME]\n"
	    "\n"
	    "Index git repository metadata into an SQLite database.\n"
	    "\n"
	    "\t-a PATH       Register a repository (no NAME; does not sync)\n"
	    "\t-t DATABASE   SQLite database path (or VIEW_DATABASE)\n"
	    "\t-c            Check repository consistency (not implemented)\n"
	    "\t-f            Fix missing objects (not implemented)\n"
	    "\t-s            Show repository status\n"
	    "\t-r            Remove a repository (not implemented)\n"
	    "\t-l            List registered repositories (no NAME)\n"
	    "\t-d            Enable debug output (disables live progress)\n"
	    "\t-v            Show the linked Git version\n"
	    "\n"
	    "Without a mode option, sync the repository named NAME.\n",
	    prog);
}

enum Mode {
	MODE_SYNC,   // default
	MODE_ADD,    // -a PATH
	MODE_CHECK,  // -c
	MODE_FIXUP,  // -f
	MODE_STATUS, // -s
	MODE_REMOVE, // -r
	MODE_LIST,   // -l
};

void
run_list(void)
{
	sqlite3_stmt *stmt = stmts[STMT_LIST_REPOSITORIES];
	// generally speaking, it would only be used once.
	sqlite3_reset(stmt);

	bool tty = isatty(STDOUT_FILENO);
	while (db_step(stmt) == SQLITE_ROW) {
		const char *name = (const char *)sqlite3_column_text(stmt, 0);
		const char *path = (const char *)sqlite3_column_text(stmt, 1);

		if (tty)
			printf("%-32s %s\n", name, path);
		else
			printf("%s\t%s\n", name, path);
	}
}

static char *
value_from_config(const char *key)
{
	char *config_path = repo_common_path(the_repository, "config");
	char *value = NULL;
	struct config_set set;

	git_configset_init(&set);
	git_configset_add_file(&set, config_path);
	git_configset_get_string(&set, key, &value);
	git_configset_clear(&set);

	free(config_path);
	return value;
}

static bool
branch_exists(struct ref_store *refs, const char *name)
{
	struct strbuf full = STRBUF_INIT;
	bool exists;

	if (starts_with(name, "refs/heads/"))
		strbuf_addstr(&full, name);
	else
		strbuf_addf(&full, "refs/heads/%s", name);
	exists = refs_ref_exists(refs, full.buf);
	strbuf_release(&full);
	return exists;
}

static char *
determine_repository_head(void)
{
	char *head = NULL;
	struct strbuf head_ref = STRBUF_INIT;
	struct ref_store *refs = get_main_ref_store(the_repository);
	const char *fallbacks[] = {
	    "main",
	    "master",
	    "dev",
	    NULL,
	};

	head = value_from_config("view.head");
	if (head && *head && branch_exists(refs, head)) {
		dbg("repository head from config: %s", head);
		goto out;
	}
	free(head);
	head = NULL;

	if (!refs_read_symbolic_ref(refs, "HEAD", &head_ref) &&
	    branch_exists(refs, head_ref.buf)) {
		head = xstrdup(head_ref.buf + strlen("refs/heads/"));
		dbg("repository head from HEAD: %s", head);
		goto out;
	}

	for (size_t i = 0; fallbacks[i]; i++) {
		if (branch_exists(refs, fallbacks[i])) {
			head = xstrdup(fallbacks[i]);
			dbg("repository head from fallback: %s", head);
			goto out;
		}
	}

out:
	strbuf_release(&head_ref);
	return head;
}

static char *
determine_repository_name(const char *path)
{
	char *name = NULL;

	name = value_from_config("view.name");
	if (name && *name) {
		dbg("repository name from config: %s", name);
		return name;
	}
	free(name);

	name = name_from_path(path);
	dbg("repository name from path: %s", name ? name : "(none)");
	return name;
}

void
run_add(const char *arg)
{
	char *path = real_pathdup(arg, 0);
	char *gitdir = NULL;
	char *name = NULL;
	char *head = NULL;

	if (!path)
		err("cannot resolve repository path: %s", arg);

	// 1. check if path is a git repository
	gitdir = gitdir_from_path(path);
	if (!gitdir)
		err("not a git repository: %s", path);

	// 2. initialize the_repository to read config
	if (repo_init(the_repository, gitdir, path) < 0)
		err("cannot initialize repository: %s", path);

	head = determine_repository_head();
	if (!head)
		err("cannot determine repository head for: %s", path);

	name = determine_repository_name(path);
	if (!name)
		err("cannot determine repository name for: %s", path);

	// 5. check if name already exists
	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_STATIC);
	int rc = db_step(stmt);
	if (rc == SQLITE_ROW) {
		const char *existing_path =
		    (const char *)sqlite3_column_text(stmt, 1);
		printf("repository '%s' already exists at: %s\n", name,
		       existing_path);
		sqlite3_reset(stmt);
		goto out;
	}

	// 6. insert repository metadata into database
	stmt = stmts[STMT_INSERT_REPOSITORY];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_STATIC);
	sqlite3_bind_text(stmt, 2, gitdir, -1, SQLITE_STATIC);
	sqlite3_bind_text(stmt, 3, head, -1, SQLITE_STATIC);

	rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to add repository: %s", sqlite3_errmsg(conn));
	test_phase(TEST_ADD);

out:
	free(head);
	free(name);
	free(gitdir);
	free(path);
}

static int64_t
get_commit_id(int64_t repository_id, const char *hash)
{
	sqlite3_stmt *stmt = stmts[STMT_GET_COMMIT_ID];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	sqlite3_bind_text(stmt, 2, hash, -1, SQLITE_STATIC);

	int64_t commit_id = 0;
	int rc = db_step(stmt);
	if (rc == SQLITE_ROW)
		commit_id = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);
	return commit_id;
}

static bool
commit_exists(int64_t repository_id, const char *hash)
{
	return get_commit_id(repository_id, hash) != 0;
}

static int64_t
insert_commit(int64_t repository_id, const char *hash, const char *parent_hash)
{
	db_batch_begin();
	sqlite3_stmt *stmt = stmts[STMT_INSERT_COMMIT];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, hash, -1, SQLITE_STATIC);
	sqlite3_bind_text(stmt, 2, parent_hash, -1, SQLITE_STATIC);
	sqlite3_bind_int64(stmt, 3, repository_id);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to insert commit %s: %s", hash,
		    sqlite3_errmsg(conn));
	int64_t commit_id = sqlite3_last_insert_rowid(conn);
	db_batch_check();
	return commit_id;
}

static int64_t
get_or_insert_path_id(const char *path)
{
	// Fast in-memory lookup for path_id.
	int64_t path_id = (intptr_t)strmap_get(&path_map, path);
	if (path_id)
		return path_id;

	// Global path keys are independent of the repository's object format.
	struct git_hash_ctx ctx;
	unsigned char digest[GIT_SHA256_RAWSZ];
	git_hash_init(&ctx, &hash_algos[GIT_HASH_SHA256]);
	git_hash_update(&ctx, path, strlen(path));
	git_hash_final(digest, &ctx);

	// Cache miss: try the database first.
	sqlite3_stmt *get_path = stmts[STMT_GET_PATH_ID];
	sqlite3_reset(get_path);
	sqlite3_bind_blob(get_path, 1, digest, PATH_HASH_LEN, SQLITE_STATIC);
	int rc = db_step(get_path);
	if (rc == SQLITE_ROW)
		path_id = sqlite3_column_int64(get_path, 0);
	sqlite3_reset(get_path);
	if (path_id)
		goto cache;

	// Not in DB either: insert a new path.
	db_batch_begin();
	sqlite3_stmt *insert_path = stmts[STMT_INSERT_PATH];
	sqlite3_reset(insert_path);
	sqlite3_bind_blob(insert_path, 1, digest, PATH_HASH_LEN, SQLITE_STATIC);
	rc = sqlite3_step(insert_path);
	if (rc != SQLITE_DONE)
		err("failed to insert path %s: %s", path, sqlite3_errmsg(conn));
	db_batch_check();
	path_id = sqlite3_last_insert_rowid(conn);

cache:
	strmap_put(&path_map, path, (void *)(intptr_t)path_id);
	return path_id;
}

static void
insert_change_row(int64_t commit_id, int64_t path_id, int64_t repository_id,
		  const char *path)
{
	db_batch_begin();
	sqlite3_stmt *stmt = stmts[STMT_INSERT_CHANGE];

	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, commit_id);
	sqlite3_bind_int64(stmt, 2, path_id);
	sqlite3_bind_int64(stmt, 3, repository_id);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to insert change for path %s: %s", path,
		    sqlite3_errmsg(conn));
	db_batch_check();
}

static void
insert_changes_for_commit(int64_t commit_id, int64_t repository_id,
			  struct commit *commit)
{
	struct diff_options opt;

	repo_diff_setup(the_repository, &opt);
	opt.flags.recursive = 1;
	opt.detect_rename = 0;
	opt.output_format = DIFF_FORMAT_NO_OUTPUT;
	diff_setup_done(&opt);

	repo_parse_commit(the_repository, commit);

	// Only diff against the first parent.
	if (commit->parents)
		diff_tree_oid(&commit->parents->item->object.oid,
			      &commit->object.oid, "", &opt);
	else
		diff_root_tree_oid(&commit->object.oid, "", &opt);

	diffcore_std(&opt);

	struct strset dir_set;
	strset_init(&dir_set);
	struct strbuf dir = STRBUF_INIT;

	for (int i = 0; i < diff_queued_diff.nr; i++) {
		struct diff_filepair *p = diff_queued_diff.queue[i];
		const char *path = p->two->path ? p->two->path : p->one->path;

		int64_t path_id = get_or_insert_path_id(path);
		if (!path_id)
			goto cleanup;

		insert_change_row(commit_id, path_id, repository_id, path);

		const char *slash = strchr(path, '/');
		while (slash) {
			const char *cur = slash;
			slash = strchr(slash + 1, '/');

			// do not create a path record for root
			if (cur == path)
				continue;

			strbuf_reset(&dir);
			strbuf_add(&dir, path, cur - path + 1);

			// deduplicated within this commit
			if (strset_contains(&dir_set, dir.buf))
				continue;

			strset_add(&dir_set, dir.buf);
			int64_t dir_id = get_or_insert_path_id(dir.buf);
			if (!dir_id)
				goto cleanup;

			insert_change_row(commit_id, dir_id, repository_id,
					  dir.buf);
		}
	}

cleanup:
	strbuf_release(&dir);
	strset_clear(&dir_set);
	diff_flush(&opt);
}

struct sync_progress {
	int64_t repository_id;
	struct progress *display;
	uint64_t commit_count;
	int64_t last_commit_id; // the largest: commit_id only grows
};

static void
walk_commit_history(int64_t repository_id, struct commit *commit,
		    struct sync_progress *progress)
{
	struct commit_list *stack = NULL;
	commit_list_insert(commit, &stack);

	while (stack) {
		struct commit *c = pop_commit(&stack);
		const char *hash = oid_to_hex(&c->object.oid);

		// If this commit is already indexed, skip it and its ancestors.
		if (commit_exists(repository_id, hash))
			continue;

		if (repo_parse_commit(the_repository, c))
			err("cannot parse commit %s", hash);

		// Record only the first parent in the commits table.
		const char *parent_hash = NULL;
		if (c->parents)
			parent_hash = oid_to_hex(&c->parents->item->object.oid);

		int64_t commit_id =
		    insert_commit(repository_id, hash, parent_hash);
		insert_changes_for_commit(commit_id, repository_id, c);
		progress->last_commit_id = commit_id;
		display_progress(progress->display, ++progress->commit_count);

		// Walk up through *all* parents.
		for (struct commit_list *p = c->parents; p; p = p->next)
			commit_list_insert(p->item, &stack);
	}
	db_batch_flush();
}

enum ref_type {
	REF_BRANCH = 0,
	REF_TAG = 1,
};

struct ref_entry {
	char *name;
	struct object_id oid; // the commit, with tags peeled
	timestamp_t date;     // commit timestamp in Unix seconds
	enum ref_type type;
};

struct ref_snapshot {
	struct ref_entry *items;
	size_t nr;
	size_t alloc;
};

static int
collect_ref(const struct reference *ref, void *cb_data)
{
	struct ref_snapshot *snapshot = cb_data;

	enum ref_type type;
	if (starts_with(ref->name, "refs/heads/"))
		type = REF_BRANCH;
	else if (starts_with(ref->name, "refs/tags/"))
		type = REF_TAG;
	else
		return 0;

	// Skip anything that does not resolve to a commit.
	struct commit *commit =
	    lookup_commit_reference_gently(the_repository, ref->oid, 1);
	if (!commit)
		return 0;

	ALLOC_GROW(snapshot->items, snapshot->nr + 1, snapshot->alloc);
	struct ref_entry *entry = &snapshot->items[snapshot->nr++];
	oidcpy(&entry->oid, &commit->object.oid);
	entry->name = xstrdup(ref->name);
	entry->date = commit->date;
	entry->type = type;
	return 0;
}

static void
ref_snapshot_clear(struct ref_snapshot *snapshot)
{
	for (size_t i = 0; i < snapshot->nr; i++)
		free(snapshot->items[i].name);
	free(snapshot->items);
	memset(snapshot, 0, sizeof(*snapshot));
}

static void
upsert_ref(int64_t repository_id, const struct ref_entry *ref)
{
	const char *hash = oid_to_hex(&ref->oid);
	int64_t commit_id = get_commit_id(repository_id, hash);
	if (!commit_id)
		err("ref %s points to unknown commit %s", ref->name, hash);

	// show_name drops the refs/heads/ or refs/tags/ prefix.
	const char *show_name = strchr(ref->name + strlen("refs/"), '/') + 1;

	sqlite3_stmt *stmt = stmts[STMT_UPSERT_REF];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, ref->name, -1, SQLITE_STATIC);
	sqlite3_bind_text(stmt, 2, show_name, -1, SQLITE_STATIC);
	sqlite3_bind_int64(stmt, 3, commit_id);
	sqlite3_bind_int64(stmt, 4, ref->date);
	sqlite3_bind_int64(stmt, 5, ref->type);
	sqlite3_bind_int64(stmt, 6, repository_id);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to insert ref %s: %s", ref->name,
		    sqlite3_errmsg(conn));
}

static void
publish_refs(int64_t repository_id, const struct ref_snapshot *snapshot,
	     int64_t published_commit_id, time_t synced_at)
{
	db_batch_flush();
	db_exec("BEGIN IMMEDIATE");

	sqlite3_stmt *stmt = stmts[STMT_UPDATE_REFS_DIRTY];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to mark refs dirty: %s", sqlite3_errmsg(conn));

	// Upsert clears is_dirty for each live ref.
	for (size_t i = 0; i < snapshot->nr; i++)
		upsert_ref(repository_id, &snapshot->items[i]);

	stmt = stmts[STMT_DELETE_DIRTY_REFS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to delete dirty refs: %s", sqlite3_errmsg(conn));

	stmt = stmts[STMT_UPDATE_PUBLISHED];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	sqlite3_bind_int64(stmt, 2, published_commit_id);
	sqlite3_bind_int64(stmt, 3, synced_at);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to update published commit: %s",
		    sqlite3_errmsg(conn));
	test_phase(TEST_PUBLISH);

	db_exec("COMMIT");
}

static void
discard_unpublished(int64_t repository_id, int64_t published_commit_id)
{
	static const int discard[] = {
	    STMT_DISCARD_ANCESTORS,
	    STMT_DISCARD_CHANGES,
	    STMT_DISCARD_COMMITS, // last: the others select from it
	};

	int discarded = 0;

	db_exec("BEGIN IMMEDIATE");
	for (size_t i = 0; i < ARRAY_SIZE(discard); i++) {
		sqlite3_stmt *stmt = stmts[discard[i]];
		sqlite3_reset(stmt);
		sqlite3_bind_int64(stmt, 1, repository_id);
		sqlite3_bind_int64(stmt, 2, published_commit_id);
		if (sqlite3_step(stmt) != SQLITE_DONE)
			err("failed to discard unpublished rows: %s",
			    sqlite3_errmsg(conn));
		discarded += sqlite3_changes(conn);
	}
	db_exec("COMMIT");

	dbg("discarded %d unpublished rows", discarded);
}

struct idmap {
	int64_t *keys;	// 0 means empty slot
	uint32_t *vals; // local_idx, UINT32_MAX = not found
	size_t cap;
	size_t size;
};

static void
idmap_init(struct idmap *m, size_t num_commits)
{
	m->cap = 32;
	while (m->cap < num_commits * 1.5)
		m->cap *= 2;
	CALLOC_ARRAY(m->keys, m->cap);
	CALLOC_ARRAY(m->vals, m->cap);
	m->size = 0;
}

static void
idmap_clear(struct idmap *m)
{
	free(m->keys);
	free(m->vals);
	m->keys = NULL;
	m->vals = NULL;
	m->cap = 0;
	m->size = 0;
}

static size_t
idmap_slot(const struct idmap *m, int64_t key)
{
	size_t i = (size_t)(key & (int64_t)(m->cap - 1));
	while (m->keys[i] != 0 && m->keys[i] != key) {
		i++;
		if (i == m->cap)
			i = 0;
	}
	return i;
}

static void
idmap_put(struct idmap *m, int64_t key, uint32_t val)
{
	size_t i = idmap_slot(m, key);
	if (m->keys[i] == 0) {
		m->size++;
		m->keys[i] = key;
	}
	m->vals[i] = val;
}

// use UINT32_MAX to indicate "not found".
static uint32_t
idmap_get(const struct idmap *m, int64_t key)
{
	size_t i = idmap_slot(m, key);
	return m->keys[i] == key ? m->vals[i] : UINT32_MAX;
}

struct backfill_index {
	uint32_t num_commits;

	struct idmap idmap; // global commit_id -> commit local_idx

	// input commit local_idx
	int64_t *commit_ids;	// -> global commit_id
	uint32_t *parent_local; // -> parent local_idx (UINT32_MAX = none)
	uint32_t *first_depth;	// -> first-parent depth (UINT32_MAX = unknown)
};

static void
backfill_index_free(struct backfill_index *idx)
{
	if (!idx)
		return;
	free(idx->commit_ids);
	free(idx->parent_local);
	free(idx->first_depth);
	idmap_clear(&idx->idmap);
	free(idx);
}

struct local_index_stack {
	uint32_t *items;
	size_t count;
	size_t alloc;
};

static void
update_first_depth(int64_t commit_id, uint32_t depth)
{
	sqlite3_stmt *stmt = stmts[STMT_UPDATE_FIRST_DEPTH];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, depth);
	sqlite3_bind_int64(stmt, 2, commit_id);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to update first_depth: %s", sqlite3_errmsg(conn));
}

static void
backfill_first_depths(struct backfill_index *idx, struct progress *progress)
{
	struct local_index_stack trail = {0};

	for (uint32_t i = 0; i < idx->num_commits; i++) {
		display_progress(progress, i);

		uint32_t curr = i;
		uint32_t depth;

		if (idx->first_depth[i] != UINT32_MAX)
			continue;

		trail.count = 0;

		while (curr != UINT32_MAX &&
		       idx->first_depth[curr] == UINT32_MAX) {
			ALLOC_GROW(trail.items, trail.count + 1, trail.alloc);
			trail.items[trail.count++] = curr;
			curr = idx->parent_local[curr];
		}

		if (curr == UINT32_MAX)
			depth = 0;
		else
			depth = idx->first_depth[curr] + 1;

		while (trail.count) {
			uint32_t v = trail.items[--trail.count];
			idx->first_depth[v] = depth;
			db_batch_begin();
			update_first_depth(idx->commit_ids[v], depth);
			db_batch_check();
			depth++;
		}
	}

	db_batch_flush();
	display_progress(progress, idx->num_commits);
	free(trail.items);
}

static struct backfill_index *
build_backfill_index(int64_t repository_id)
{
	struct backfill_index *idx = xcalloc(1, sizeof(*idx));
	struct backfill_index *result = NULL;

	sqlite3_stmt *stmt = stmts[STMT_BACKFILL_LOAD_COMMITS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);

	int64_t *commit_ids = NULL;
	int64_t *parent_ids = NULL;
	size_t commit_ids_alloc = 0;
	size_t parent_ids_alloc = 0;
	size_t first_depth_alloc = 0;
	uint32_t num = 0; // local index, starts at 0

	while (db_step(stmt) == SQLITE_ROW) {
		ALLOC_GROW(commit_ids, num + 1, commit_ids_alloc);
		ALLOC_GROW(parent_ids, num + 1, parent_ids_alloc);

		commit_ids[num] = sqlite3_column_int64(stmt, 0);
		if (sqlite3_column_type(stmt, 1) == SQLITE_NULL)
			parent_ids[num] = 0;
		else
			parent_ids[num] = sqlite3_column_int64(stmt, 1);

		ALLOC_GROW(idx->first_depth, num + 1, first_depth_alloc);
		if (sqlite3_column_type(stmt, 2) == SQLITE_NULL)
			idx->first_depth[num] = UINT32_MAX;
		else
			idx->first_depth[num] = sqlite3_column_int64(stmt, 2);

		num++;

		if (num == UINT32_MAX)
			err("backfill index reached UINT32_MAX commits");
	}

	REALLOC_ARRAY(commit_ids, num);
	REALLOC_ARRAY(idx->first_depth, num);

	idx->commit_ids = commit_ids;
	idx->num_commits = num;

	if (num == 0)
		goto cleanup;

	idmap_init(&idx->idmap, num);
	for (uint32_t i = 0; i < num; i++)
		idmap_put(&idx->idmap, idx->commit_ids[i], i);

	CALLOC_ARRAY(idx->parent_local, num);
	for (uint32_t i = 0; i < num; i++) {
		idx->parent_local[i] = UINT32_MAX;
		int64_t parent_id = parent_ids[i];
		if (!parent_id)
			continue;

		uint32_t parent_local = idmap_get(&idx->idmap, parent_id);
		if (parent_local == UINT32_MAX)
			err("parent %" PRId64 " not found in backfill index",
			    parent_id);
		idx->parent_local[i] = parent_local;
	}

	result = idx;

cleanup:
	free(parent_ids);
	if (!result)
		backfill_index_free(idx);
	return result;
}

struct backfill_buf {
	uint8_t *bitmap;
	size_t bitmap_size;
	uint32_t *pending;
	size_t pending_cap;
};

static void
update_change(int64_t path_id, int64_t commit_id, int64_t last_commit_id,
	      uint32_t first_depth)
{
	db_batch_begin();
	sqlite3_stmt *stmt = stmts[STMT_BACKFILL_UPDATE_CHANGE];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, last_commit_id);
	sqlite3_bind_int64(stmt, 2, commit_id);
	sqlite3_bind_int64(stmt, 3, path_id);
	sqlite3_bind_int64(stmt, 4, first_depth);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to backfill change: %s", sqlite3_errmsg(conn));
	db_batch_check();
}

static void
backfill_one_path(int64_t path_id, int64_t repository_id,
		  const struct backfill_index *idx, struct backfill_buf *buf)
{
	sqlite3_stmt *get_commits = stmts[STMT_BACKFILL_PATH_COMMITS];

	memset(buf->bitmap, 0, buf->bitmap_size);
	size_t pending_count = 0;

	// Build bitmap of all commits that touched this path in this
	// repository, and collect pending commit_ids that need updating.
	sqlite3_reset(get_commits);
	sqlite3_bind_int64(get_commits, 1, path_id);
	sqlite3_bind_int64(get_commits, 2, repository_id);
	while (db_step(get_commits) == SQLITE_ROW) {
		int64_t commit_id = sqlite3_column_int64(get_commits, 0);
		int need_update = sqlite3_column_int(get_commits, 1);

		uint32_t commit_local = idmap_get(&idx->idmap, commit_id);
		if (commit_local == UINT32_MAX)
			err("commit %" PRId64 " not found in backfill index",
			    commit_id);

		buf->bitmap[commit_local / 8] |= 1u << (commit_local % 8);

		if (need_update) {
			ALLOC_GROW(buf->pending, pending_count + 1,
				   buf->pending_cap);
			buf->pending[pending_count++] = commit_local;
		}
	}

	// For each pending commit, walk first-parent chain.
	for (size_t i = 0; i < pending_count; i++) {
		uint32_t curr = buf->pending[i];
		uint32_t last = curr;

		uint32_t ancestor = idx->parent_local[curr];
		while (ancestor != UINT32_MAX) {
			if (buf->bitmap[ancestor / 8] &
			    (1u << (ancestor % 8))) {
				last = ancestor;
				break;
			}
			ancestor = idx->parent_local[ancestor];
		}

		update_change(path_id, idx->commit_ids[curr],
			      idx->commit_ids[last], idx->first_depth[curr]);
	}
}

static uint64_t
backfill_repository(int64_t repository_id)
{
	dbg("backfilling repository %" PRId64, repository_id);

	if (show_progress)
		fprintf(stderr, "preparing backfill index...\n");
	struct backfill_index *idx = build_backfill_index(repository_id);
	if (!idx)
		return 0;

	struct progress *depths =
	    progress_start("computing first-parent depths", idx->num_commits);

	backfill_first_depths(idx, depths);
	stop_progress_msg(&depths, "done");
	test_phase(TEST_BACKFILL);

	// List paths with at least one unfilled change in this repository.
	// Read them all first: an open cursor would pin the WAL (db_step).
	int64_t *path_ids = NULL;
	size_t path_total = 0, path_ids_alloc = 0;
	sqlite3_stmt *list_paths = stmts[STMT_BACKFILL_LIST_PATHS];
	sqlite3_reset(list_paths);
	sqlite3_bind_int64(list_paths, 1, repository_id);
	while (db_step(list_paths) == SQLITE_ROW) {
		ALLOC_GROW(path_ids, path_total + 1, path_ids_alloc);
		path_ids[path_total++] = sqlite3_column_int64(list_paths, 0);
	}
	if (!path_total) {
		free(path_ids);
		backfill_index_free(idx);
		return 0;
	}

	struct progress *paths =
	    progress_start("backfilling paths", path_total);
	display_progress(paths, 0);

	size_t bitmap_size = (idx->num_commits + 7) / 8;
	struct backfill_buf buf = {
	    .bitmap = NULL,
	    .bitmap_size = bitmap_size,
	    .pending = NULL,
	    .pending_cap = 0,
	};
	CALLOC_ARRAY(buf.bitmap, bitmap_size);

	for (size_t i = 0; i < path_total; i++) {
		backfill_one_path(path_ids[i], repository_id, idx, &buf);
		display_progress(paths, i + 1);
	}
	db_batch_flush();
	stop_progress_msg(&paths, "done");

	free(path_ids);
	free(buf.pending);
	free(buf.bitmap);
	backfill_index_free(idx);

	dbg("backfill done for repository %" PRId64, repository_id);
	return path_total;
}

void
run_sync(const char *name)
{
	uint64_t started_at = getnanotime();
	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_STATIC);

	int rc = db_step(stmt);
	if (rc != SQLITE_ROW)
		err("repository not found: %s", name);

	int64_t repository_id = sqlite3_column_int64(stmt, 0);
	char *gitdir = xstrdup((const char *)sqlite3_column_text(stmt, 1));
	int64_t published_commit_id = sqlite3_column_int64(stmt, 2); // NULL: 0
	sqlite3_reset(stmt);

	discard_unpublished(repository_id, published_commit_id);

	if (repo_init(the_repository, gitdir, NULL) < 0)
		err("cannot initialize repository: %s", gitdir);

	// Do not cache the raw commit object buffers; we only need parsed
	// metadata.
	save_commit_buffer = 0;

	// Reduce Git's internal caches; we stream objects and don't need big
	// caches.
	the_repository->settings.delta_base_cache_limit = 0;

	// Initialize on-demand cache for path lookups.
	strmap_init(&path_map);

	dbg("syncing repository %" PRId64 ": %s", repository_id, gitdir);

	time_t synced_at = time(NULL);
	struct ref_snapshot snapshot = {0};
	refs_for_each_ref(get_main_ref_store(the_repository), collect_ref,
			  &snapshot);

	// Walk each ref's history, inserting commits and changes as we go
	struct sync_progress progress = {
	    .repository_id = repository_id,
	    .display = progress_start("indexing new commits", 0),
	};
	display_progress(progress.display, 0);
	for (size_t i = 0; i < snapshot.nr; i++) {
		struct commit *commit =
		    lookup_commit(the_repository, &snapshot.items[i].oid);
		walk_commit_history(repository_id, commit, &progress);
	}
	stop_progress_msg(&progress.display, "done");

	strmap_clear(&path_map, 0);
	free(gitdir);
	repo_clear(the_repository);

	uint64_t paths_backfilled = 0;
	if (progress.last_commit_id) {
		test_phase(TEST_WALK);
		paths_backfilled = backfill_repository(repository_id);
		published_commit_id = progress.last_commit_id;
	}
	publish_refs(repository_id, &snapshot, published_commit_id, synced_at);

	fprintf(stderr,
		"%s: %" PRIu64 " new commits, %zu refs scanned, "
		"%" PRIu64 " paths backfilled - %.2fs\n",
		name, progress.commit_count, snapshot.nr, paths_backfilled,
		(double)(getnanotime() - started_at) / 1000000000.0);
	ref_snapshot_clear(&snapshot);
}

void
run_status(const char *name)
{
	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_STATIC);

	int rc = db_step(stmt);
	if (rc != SQLITE_ROW)
		err("repository not found: %s", name);

	int64_t repository_id = sqlite3_column_int64(stmt, 0);
	char *path = xstrdup((const char *)sqlite3_column_text(stmt, 1));
	char synced[64] = "never";
	if (sqlite3_column_type(stmt, 3) != SQLITE_NULL) {
		time_t t = sqlite3_column_int64(stmt, 3);
		struct tm tm;
		strftime(synced, sizeof(synced), "%Y-%m-%d %H:%M:%S %z",
			 localtime_r(&t, &tm));
	}
	sqlite3_reset(stmt);

	int64_t commits = 0;
	int64_t changes = 0;
	int64_t branches = 0;
	int64_t tags = 0;

	stmt = stmts[STMT_STATUS_COMMIT_COUNT];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (db_step(stmt) == SQLITE_ROW)
		commits = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);

	stmt = stmts[STMT_STATUS_CHANGE_COUNT];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (db_step(stmt) == SQLITE_ROW)
		changes = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);

	stmt = stmts[STMT_STATUS_REF_COUNTS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	while (db_step(stmt) == SQLITE_ROW) {
		int ref_type = sqlite3_column_int(stmt, 0);
		int64_t count = sqlite3_column_int64(stmt, 1);
		switch (ref_type) {
		case 0:
			branches = count;
			break;
		case 1:
			tags = count;
			break;
		default:
			err("type not implemented yet");
		}
	}

	printf("repository: %s\n", name);
	printf("path:       %s\n", path);
	printf("synced:     %s\n", synced);
	printf("commits:    %" PRId64 "\n", commits);
	printf("changes:    %" PRId64 "\n", changes);
	printf("references: %" PRId64 " ", branches + tags);
	printf("(branches: %" PRId64 ", tags: %" PRId64 ")\n", branches, tags);
	free(path);
}

int
main(int argc, char *const argv[])
{
	const char *path = NULL;
	const char *name = NULL;
	const char *database = NULL;
	int i = 0;
	enum Mode mode = MODE_SYNC;

	while ((i = getopt(argc, argv, "a:t:cfsrldhv")) != -1) {
		switch (i) {
		case 'a':
			path = optarg;
			mode = MODE_ADD;
			break;
		case 't':
			database = optarg;
			break;
		case 'c':
			mode = MODE_CHECK;
			break;
		case 'f':
			mode = MODE_FIXUP;
			break;
		case 's':
			mode = MODE_STATUS;
			break;
		case 'r':
			mode = MODE_REMOVE;
			break;
		case 'l':
			mode = MODE_LIST;
			break;
		case 'd':
			debug = true;
			break;
		case 'v':
			printf("libgit.a: %s\n", git_version_string);
			return 0;
		case 'h':
			print_usage(stdout, argv[0]);
			return 0;
		default:
			print_usage(stderr, argv[0]);
			return 1;
		}
	}

	if (database == NULL) {
		database = getenv("VIEW_DATABASE");
	}
	if (database == NULL)
		err("database path not specified");

	if (mode == MODE_ADD) {
		if (path == NULL)
			err("-a requires PATH");
		if (argv[optind] != NULL)
			err("-a does not take NAME");
	} else if (mode == MODE_LIST) {
		if (argv[optind] != NULL)
			err("-l does not take arguments");
	} else {
		if (argv[optind] == NULL || argv[optind + 1] != NULL)
			err("exactly one NAME required");
		name = argv[optind];
	}

	if (mode == MODE_CHECK || mode == MODE_FIXUP || mode == MODE_REMOVE)
		err("mode not implemented yet");

	show_progress = isatty(STDERR_FILENO) && !debug;
	if (mode == MODE_ADD || mode == MODE_SYNC)
		lock_database(database);
	conn = db_open(database);

	switch (mode) {
	case MODE_LIST:
		run_list();
		break;
	case MODE_ADD:
		run_add(path);
		break;
	case MODE_STATUS:
		run_status(name);
		break;
	case MODE_SYNC:
		run_sync(name);
		break;
	default:
		err("mode not implemented yet");
		break;
	}
	test_finish();

	db_close();
	unlock_database();
	return 0;
}
