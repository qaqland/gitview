#define USE_THE_REPOSITORY_VARIABLE
#include "git-compat-util.h"

#include <inttypes.h>
#include <math.h>
#include <sqlite3.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/file.h>
#include <sys/resource.h>
#include <sys/stat.h>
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
#include "quote.h"
#include "refs.h"
#include "repository.h"
#include "setup.h"
#include "strbuf.h"
#include "strmap.h"
#include "trace.h"
#include "utf8.h"
#include "version.h"

#ifndef GITVIEW_VERSION
#error "GITVIEW_VERSION is not defined; build with Meson"
#endif

#define PRINTF_FMT(fmt, args) __attribute__((format(printf, fmt, args)))

static bool show_progress = false;
static bool progress_active = false;

#define NS_PER_SEC 1000000000ULL

static double
seconds(uint64_t ns)
{
	return (double)ns / NS_PER_SEC;
}

// A first sync of benchmarks/git.git (86479 commits):
//
//	 started   : 2026-12-10 15:19:40 +0800
//	 name      : git
//	 path      : .../benchmarks/git.git
//	 refs      : 12 branches, 1015 tags, 0.02s
//	 walk      : 86479 new commits, 9.82s
//	 bf.load   : 86479 commits, 0.06s
//	 bf.depths : 86479 depths updated, 1.77s
//	 bf.list   : 8168 paths, 0.05s
//	 bf.paths  : 412340 changes updated, 1.30s
//	 publish   : 1027 refs, 0.00s
//	 wal       : 4 checkpoints, 0.38s total
//	 database  : 45.8M (+45.7M), 205.2M written
//	 usage     : sync 13.05s, cpu 12.86s, off-cpu 0.19s, peak 462.4M
#define LABEL_WIDTH 10
#define LABEL_FORMAT " %-*.*s"
#define LABEL_ARGS(label) LABEL_WIDTH, (LABEL_WIDTH - 1), (label)

static void
clear_progress_line(void)
{
	if (progress_active) {
		fputs("\r\033[K", stderr);
		progress_active = false;
	}
}

static void
emit_line(const char *label, const char *value)
{
	const char *eol = progress_active ? "\033[K\n" : "\n";
	fprintf(stderr, LABEL_FORMAT ": %s%s", LABEL_ARGS(label), value, eol);
	progress_active = false;
}

static void
emit_progress(const char *label, const char *value)
{
	fprintf(stderr, LABEL_FORMAT ": %s\033[K\r", LABEL_ARGS(label), value);
	progress_active = true;
}

PRINTF_FMT(2, 3)
static void
print_field(const char *label, const char *fmt, ...)
{
	struct strbuf value = STRBUF_INIT;
	va_list ap;
	va_start(ap, fmt);
	strbuf_vaddf(&value, fmt, ap);
	va_end(ap);
	emit_line(label, value.buf);
	strbuf_release(&value);
}

// Clear the progress line before libgit prints a diagnostic.
static report_fn git_warning;
static report_fn git_error;

static void
report_warning(const char *fmt, va_list ap)
{
	clear_progress_line();
	git_warning(fmt, ap);
}

static void
report_error(const char *fmt, va_list ap)
{
	clear_progress_line();
	git_error(fmt, ap);
}

NORETURN
static void
report_die(const char *fmt, va_list ap)
{
	clear_progress_line();
	get_die_message_routine()(fmt, ap);
	exit(128);
}

NORETURN
PRINTF_FMT(1, 2)
static void
err(const char *fmt, ...)
{
	va_list ap;
	va_start(ap, fmt);
	report_error(fmt, ap);
	va_end(ap);
	exit(EXIT_FAILURE);
}

#define PROGRESS_INTERVAL_NS (200 * 1000 * 1000ULL)
#define SQLITE_PROGRESS_STEPS 20000

// One step of a run, updated in place on a TTY and finalized as one line.
struct phase {
	const char *label;
	const char *unit; // singular, NULL: no counter
	uint64_t total;	  // 0: no percentage
	uint64_t count;
	uint64_t wall_start;
	uint64_t last_draw;
	const char *status; // shown once it stalls
	uint64_t status_start;
	uint64_t status_due; // next draw time
	bool status_visible; // last progress draw included a status suffix
	struct strbuf result;
};

static struct phase phase;

static void
add_unit(struct strbuf *buf, uint64_t n, const char *unit)
{
	strbuf_addch(buf, ' ');
	strbuf_addstr(buf, unit);
	if (n != 1)
		strbuf_addstr(buf, ends_with(unit, "ch") ? "es" : "s");
}

// "1 commit", "2 branches", or just "3" as in "3 deleted".
static void
add_count(struct strbuf *buf, uint64_t count, const char *unit)
{
	strbuf_addf(buf, "%" PRIu64, count);
	if (unit)
		add_unit(buf, count, unit);
}

// Skip in-place redraws when backgrounded so we do not garble the shell.
static bool
is_foreground_stderr(void)
{
	pid_t tpgrp = tcgetpgrp(STDERR_FILENO);
	return tpgrp < 0 || tpgrp == getpgid(0);
}

static void
phase_draw_at(uint64_t now, const char *status)
{
	if (!show_progress || !phase.unit)
		return;
	phase.last_draw = now;
	if (!is_foreground_stderr())
		return;

	struct strbuf buf = STRBUF_INIT;
	if (phase.total) {
		// " 25% (1/4) paths": the unit describes the total.
		unsigned pct = phase.count * 100 / phase.total;
		strbuf_addf(&buf, "%3u%% (%" PRIu64 "/%" PRIu64 ")", pct,
			    phase.count, phase.total);
		add_unit(&buf, phase.total, phase.unit);
	} else {
		// "42 commits"
		add_count(&buf, phase.count, phase.unit);
	}
	if (status) {
		// "42 commits, committing"
		strbuf_addf(&buf, ", %s", status);
	}
	emit_progress(phase.label, buf.buf);
	phase.status_visible = status != NULL;
	strbuf_release(&buf);
}

static void
phase_flash(const char *msg)
{
	if (!msg && !phase.status_visible)
		return;
	phase_draw_at(getnanotime(), msg);
}

static void
phase_begin(const char *label, const char *unit, uint64_t total)
{
	uint64_t now = getnanotime();
	phase = (struct phase){
	    .label = label,
	    .unit = unit,
	    .total = total,
	    .wall_start = now,
	    .last_draw = now,
	    .result = STRBUF_INIT,
	};
}

static void
status_restart(uint64_t now)
{
	phase.status_start = now;
	phase.status_due = now + PROGRESS_INTERVAL_NS;
}

static void
phase_status(const char *status)
{
	phase.status = status;
	if (status)
		status_restart(getnanotime());
	else
		phase_flash(NULL);
}

static void
phase_status_tick(void)
{
	if (!show_progress || !phase.unit || !phase.status)
		return;
	uint64_t now = getnanotime();
	if (now < phase.status_due)
		return;
	uint64_t sec = (now - phase.status_start) / NS_PER_SEC;
	phase.status_due = phase.status_start + (sec + 1) * NS_PER_SEC;
	if (!sec) {
		phase_draw_at(now, phase.status);
		return;
	}
	struct strbuf buf = STRBUF_INIT;
	strbuf_addf(&buf, "%s (%" PRIu64 "s)", phase.status, sec);
	phase_draw_at(now, buf.buf);
	strbuf_release(&buf);
}

static inline void
phase_poll(size_t i)
{
	if ((i & 4095) == 0)
		phase_status_tick();
}

static void
phase_message(const char *msg)
{
	if (!show_progress) {
		emit_line(phase.label, msg);
		return;
	}
	if (is_foreground_stderr())
		emit_progress(phase.label, msg);
}

static void
phase_update(uint64_t count)
{
	phase.count = count;
	if (!show_progress || !phase.unit)
		return;
	uint64_t now = getnanotime();
	if (now - phase.last_draw < PROGRESS_INTERVAL_NS)
		return;
	if (phase.status)
		status_restart(now);
	phase_draw_at(now, NULL);
}

// Report work done when it differs from the progress counter.
static void
phase_result(uint64_t count, const char *unit)
{
	if (phase.result.len)
		strbuf_addstr(&phase.result, ", ");
	add_count(&phase.result, count, unit);
}

static void
phase_release(void)
{
	clear_progress_line();
	strbuf_release(&phase.result);
	phase = (struct phase){0};
}

static void
phase_end(const char *action)
{
	struct strbuf *result = &phase.result;
	if (!result->len && phase.unit)
		phase_result(phase.count, phase.unit);
	if (action) {
		if (result->len)
			strbuf_addch(result, ' ');
		strbuf_addstr(result, action);
	}
	if (result->len)
		strbuf_addstr(result, ", ");
	strbuf_addf(result, "%.2fs", seconds(getnanotime() - phase.wall_start));
	emit_line(phase.label, result->buf);
	phase_release();
}

static off_t
file_size(const char *path)
{
	struct stat st;
	return stat(path, &st) == 0 ? st.st_size : 0;
}

struct sync_sample {
	uint64_t wall;
	off_t db_size;	   // main database file only, excluding the WAL
	uint64_t cpu;	   // user + system, nanoseconds
	uint64_t peak_rss; // bytes, never decreases
	uint64_t written;  // bytes sent to storage
};

static struct sync_sample
sample_sync(const char *database)
{
	struct sync_sample sample = {.wall = getnanotime()};

	struct timespec ts;
	if (clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &ts) == 0)
		sample.cpu = (uint64_t)ts.tv_sec * NS_PER_SEC + ts.tv_nsec;

	struct rusage ru;
	if (getrusage(RUSAGE_SELF, &ru) == 0) {
		// Linux reports peak RSS in KiB and output in 512-byte blocks.
		sample.peak_rss = (uint64_t)ru.ru_maxrss * 1024;
		sample.written = (uint64_t)ru.ru_oublock * 512;
	}
	sample.db_size = file_size(database);
	return sample;
}

static void
add_size(struct strbuf *sb, double bytes, bool show_sign)
{
	const char units[] = "KMGT";
	double value = bytes / 1024;
	size_t i = 0;
	while (units[i + 1] != '\0' && fabs(value) >= 1024) {
		value /= 1024;
		i++;
	}
	int precision = i == 0 ? 0 : 1;
	strbuf_addf(sb, show_sign ? "%+.*f%c" : "%.*f%c", precision, value,
		    units[i]);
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
	STMT_REMOVE_REFS,
	STMT_REMOVE_ANCESTORS,
	STMT_REMOVE_CHANGES,
	STMT_REMOVE_COMMITS,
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
	STMT_BACKFILL_COUNT_COMMITS,
	STMT_BACKFILL_LOAD_COMMITS,
	STMT_UPDATE_FIRST_DEPTH,

	STMT_STATUS_COMMIT_COUNT,
	STMT_STATUS_CHANGE_COUNT,
	STMT_STATUS_REF_COUNTS,

	// keep COUNT after the last prepared statement
	STMT_COUNT,

	// Prepared manually.
	STMT_CHECK_SCHEMA_VERSION,
};

// clang-format off
const char *texts[] = {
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
	[STMT_REMOVE_REFS] = SQL(
		DELETE FROM refs
		 WHERE repository_id = ?1;
	),
	[STMT_REMOVE_ANCESTORS] = SQL(
		DELETE FROM ancestors
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE repository_id = ?1
		       );
	),
	[STMT_REMOVE_CHANGES] = SQL(
		DELETE FROM changes
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE repository_id = ?1
		       );
	),
	[STMT_REMOVE_COMMITS] = SQL(
		DELETE FROM commits
		 WHERE repository_id = ?1;
	),
	[STMT_DELETE_REPOSITORY] = SQL(
		DELETE FROM repositories
		 WHERE repository_id = ?1;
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
	[STMT_DISCARD_ANCESTORS] = SQL(
		DELETE FROM ancestors
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE repository_id = ?1
		          AND commit_id > ?2
		       );
	),
	[STMT_DISCARD_CHANGES] = SQL(
		DELETE FROM changes
		 WHERE commit_id IN (
		       SELECT commit_id
		         FROM commits
		        WHERE repository_id = ?1
		          AND commit_id > ?2
		       );
	),
	[STMT_DISCARD_COMMITS] = SQL(
		DELETE FROM commits
		 WHERE repository_id = ?1
		   AND commit_id > ?2;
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
		INSERT OR IGNORE INTO changes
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
	[STMT_BACKFILL_LIST_PATHS] = SQL(
		SELECT DISTINCT +path_id
		  FROM changes
		 WHERE commit_id >= ?2
		   AND +repository_id = ?1
		   AND last_commit_id IS NULL;
	),
	[STMT_BACKFILL_PATH_COMMITS] = SQL(
		SELECT cg.commit_id
		     , cg.commit_id > ?3 AS need_update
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
	[STMT_BACKFILL_COUNT_COMMITS] = SQL(
		SELECT COUNT(*)
		  FROM commits
		 WHERE repository_id = ?1;
	),
	[STMT_BACKFILL_LOAD_COMMITS] = SQL(
		SELECT commit_id
		     , commit_hash
		     , parent_hash
		     , first_depth
		  FROM commits
		 WHERE repository_id = ?1
		 ORDER BY commit_id;
	),
	[STMT_UPDATE_FIRST_DEPTH] = SQL(
		UPDATE commits
		   SET first_depth = ?1
		 WHERE commit_id = ?2;
	),
	[STMT_STATUS_COMMIT_COUNT] = SQL(
		SELECT COUNT(*)
		  FROM commits
		 WHERE repository_id = ?1
		   AND commit_id <= ?2;
	),
	[STMT_STATUS_CHANGE_COUNT] = SQL(
		SELECT COUNT(*)
		  FROM changes AS cg
		  JOIN commits AS c
		    ON c.commit_id = cg.commit_id
		 WHERE c.repository_id = ?1
		   AND c.commit_id <= ?2;
	),
	[STMT_STATUS_REF_COUNTS] = SQL(
		SELECT ref_type
		     , COUNT(*)
		  FROM refs
		 WHERE repository_id = ?1
		 GROUP BY ref_type;
	),
	[STMT_CHECK_SCHEMA_VERSION] = SQL(
		SELECT user_version
		     , EXISTS (SELECT 1 FROM sqlite_schema)
		  FROM pragma_user_version;
	),
};
// clang-format on

static sqlite3 *conn = NULL;
static sqlite3_stmt *stmts[STMT_COUNT];

// Sync only.
static int64_t repository_id;
static size_t oid_rawsz;
static struct strmap path_map;

static int
db_step(sqlite3_stmt *stmt)
{
	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_ROW && rc != SQLITE_DONE)
		err("database query failed: %s", sqlite3_errmsg(conn));
	return rc;
}

// WAL pages before an automatic checkpoint (SQLite default: 1000).
#ifndef DB_WAL_AUTOCHECKPOINT
#define DB_WAL_AUTOCHECKPOINT 16384
#endif

// Test-only hooks, compiled into view-index-test with -DVIEW_INDEX_TEST.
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

static void
test_wal_commit(void)
{
	if (++test.commits == test.crash_commit)
		raise(SIGKILL);
}

static void
test_init(const char *path)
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
test_phase(enum test_phase point)
{
	if (point == test.crash_phase)
		raise(SIGKILL);
	if (point == test.pause_phase && !test.paused) {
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
#define test_init(path) ((void)(path))
#define test_wal_commit() ((void)0)
#define test_phase(phase) ((void)(phase))
#define test_finish() ((void)0)
#endif

struct wal_stats {
	uint64_t checkpoints;
	uint64_t elapsed; // nanoseconds, including automatic checkpoints
};

static struct wal_stats wal;

static int
db_checkpoint(sqlite3 *db, const char *name, int mode)
{
	uint64_t start = getnanotime();
	int rc = sqlite3_wal_checkpoint_v2(db, name, mode, NULL, NULL);
	wal.elapsed += getnanotime() - start;
	wal.checkpoints++;
	if (rc != SQLITE_OK && rc != SQLITE_BUSY)
		warning("WAL checkpoint failed: %s", sqlite3_errmsg(db));
	return rc;
}

// Replaces sqlite3_wal_autocheckpoint().
static int
wal_hook(void *, sqlite3 *db, const char *name, int frames)
{
	test_wal_commit();
	if (frames >= DB_WAL_AUTOCHECKPOINT) {
		phase_flash("checkpointing WAL");
		db_checkpoint(db, name, SQLITE_CHECKPOINT_PASSIVE);
		phase_flash(NULL);
	}
	return SQLITE_OK; // Already committed.
}

static void
print_wal_stats(int rc)
{
	struct strbuf buf = STRBUF_INIT;
	add_count(&buf, wal.checkpoints, "checkpoint");
	strbuf_addf(&buf, ", %.2fs total", seconds(wal.elapsed));
	if (rc == SQLITE_BUSY)
		strbuf_addstr(&buf, ", busy");
	else if (rc != SQLITE_OK)
		strbuf_addstr(&buf, ", failed");
	emit_line("wal", buf.buf);
	strbuf_release(&buf);
}

static int
db_progress_hook(void *)
{
	phase_status_tick();
	return 0;
}

#define DB_SCHEMA_MAJOR 1u
#define DB_SCHEMA_MINOR 0u
#define DB_SCHEMA_VERSION ((DB_SCHEMA_MAJOR << 16) | DB_SCHEMA_MINOR)

static void
db_check_version(sqlite3 *db, const char *path)
{
	const char *sql = texts[STMT_CHECK_SCHEMA_VERSION];
	sqlite3_stmt *stmt;
	int rc = sqlite3_prepare_v2(db, sql, -1, &stmt, NULL);
	if (rc != SQLITE_OK || sqlite3_step(stmt) != SQLITE_ROW)
		err("cannot read schema version: %s", sqlite3_errmsg(db));
	uint32_t version = (uint32_t)sqlite3_column_int(stmt, 0);
	bool has_schema = sqlite3_column_int(stmt, 1);
	sqlite3_finalize(stmt);

	if (version == 0 && !has_schema)
		goto stamp;

	unsigned major = version >> 16, minor = version & 0xffff;
	if (major != DB_SCHEMA_MAJOR)
		err("unsupported database schema version %u.%u "
		    "(expected %u.%u): %s",
		    major, minor, DB_SCHEMA_MAJOR, DB_SCHEMA_MINOR, path);
	if (minor != DB_SCHEMA_MINOR)
		warning("database schema version %u.%u (expected %u.%u): %s",
			major, minor, DB_SCHEMA_MAJOR, DB_SCHEMA_MINOR, path);
	return;

stamp:
	char *pragma = xstrfmt("PRAGMA user_version = %u;", DB_SCHEMA_VERSION);
	char *errmsg = NULL;
	rc = sqlite3_exec(db, pragma, NULL, NULL, &errmsg);
	free(pragma);
	if (rc != SQLITE_OK)
		err("cannot set schema version: %s",
		    errmsg ? errmsg : sqlite3_errmsg(db));
}

static sqlite3 *
db_open(const char *path)
{
	sqlite3 *db = NULL;

	int rc = sqlite3_open_v2(
	    path, &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, NULL);
	if (rc != SQLITE_OK)
		err("cannot open database '%s': %s", path, sqlite3_errmsg(db));
	sqlite3_busy_timeout(db, 5000);

	test_init(path);
	sqlite3_wal_hook(db, wal_hook, NULL);
	if (show_progress)
		sqlite3_progress_handler(db, SQLITE_PROGRESS_STEPS,
					 db_progress_hook, NULL);

	db_check_version(db, path);

	const char schema[] = {
#embed "init.sql"
	    , '\0'};

	char *errmsg = NULL;
	rc = sqlite3_exec(db, schema, NULL, NULL, &errmsg);
	if (rc != SQLITE_OK)
		err("cannot initialize database '%s': %s", path,
		    errmsg ? errmsg : sqlite3_errmsg(db));

	for (int i = 0; i < STMT_COUNT; i++) {
		rc = sqlite3_prepare_v2(db, texts[i], -1, &stmts[i], NULL);
		if (rc != SQLITE_OK)
			err("cannot prepare statement %2d: %s", i,
			    sqlite3_errmsg(db));
	}

	return db;
}

static void
db_close(void)
{
	if (conn == NULL)
		return;

	for (int i = 0; i < STMT_COUNT; i++) {
		sqlite3_finalize(stmts[i]);
	}

	sqlite3_close(conn);
	conn = NULL;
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
#define DB_BATCH_SIZE 65536
#endif

#define DB_COMMIT_PROGRESS_ROWS 16384

static size_t db_batch_count = 0;
static int64_t db_commit_changes = 0;

static void
db_commit(void)
{
	int64_t total = sqlite3_total_changes64(conn);
	int64_t changes = total - db_commit_changes;
	db_commit_changes = total;

	if (changes >= DB_COMMIT_PROGRESS_ROWS)
		phase_flash("committing");
	db_exec("COMMIT");
	phase_flash(NULL);
}

static void
db_batch_begin(void)
{
	if (db_batch_count == 0)
		db_exec("BEGIN IMMEDIATE");
}

static void
db_batch_commit(void)
{
	db_commit();
	db_batch_count = 0;
}

static void
db_batch_check(void)
{
	db_batch_count++;
	if (db_batch_count >= DB_BATCH_SIZE)
		db_batch_commit();
}

static void
db_batch_flush(void)
{
	if (db_batch_count != 0)
		db_batch_commit();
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
		phase_begin("lock", NULL, 0);
		phase_message("waiting for another writer");
		if (flock(lock_fd, LOCK_EX) < 0)
			err("cannot lock '%s': %s", path.buf, strerror(errno));
		phase_end("waited");
	}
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
	    "\t-s            Show repository status\n"
	    "\t-r            Remove NAME from the index\n"
	    "\t-l            List registered repositories (no NAME)\n"
	    "\t-v            Show the version\n"
	    "\n"
	    "Without a mode option, sync the repository named NAME.\n",
	    prog);
}

enum Mode {
	MODE_SYNC = 1 << 0,   // default, no option
	MODE_ADD = 1 << 1,    // -a PATH
	MODE_STATUS = 1 << 2, // -s NAME
	MODE_REMOVE = 1 << 3, // -r NAME
	MODE_LIST = 1 << 4,   // -l
};

static void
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

static char *
determine_repository_head(void)
{
	char *head = NULL;
	const char *branch = NULL;
	struct strbuf head_ref = STRBUF_INIT;
	struct ref_store *refs = get_main_ref_store(the_repository);

	if (!refs_read_symbolic_ref(refs, "HEAD", &head_ref) &&
	    skip_prefix(head_ref.buf, "refs/heads/", &branch)) {
		if (is_utf8(branch)) {
			head = xstrdup(branch);
		} else {
			struct strbuf quoted = STRBUF_INIT;
			quote_c_style(branch, &quoted, NULL, 0);
			warning("no repository head: non-UTF-8 branch %s",
				quoted.buf);
			strbuf_release(&quoted);
		}
	} else {
		warning("no repository head: HEAD is not on a branch");
	}

	strbuf_release(&head_ref);
	return head;
}

static char *
determine_repository_name(const char *path)
{
	char *name = value_from_config("repo.name");
	if (!name)
		name = name_from_path(path);
	if (!name || !*name)
		err("repository name must not be empty");

	static const char *const reserved[] = {"-", ".", ".."};
	for (size_t i = 0; i < ARRAY_SIZE(reserved); i++) {
		if (!strcmp(name, reserved[i]))
			err("reserved repository name: %s", name);
	}
	if (strchr(name, '/'))
		err("repository name cannot contain '/'");

	const char *p = name;
	for (int count = 0; *p; count++) {
		if (count == 32)
			err("repository name exceeds 32 characters");
		int width = utf8_width(&p, NULL); // advances by one code point
		if (!p)
			err("repository name is not valid UTF-8");
		if (width < 0)
			err("repository name contains a control character");
	}
	return name;
}

static void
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

	name = determine_repository_name(path);

	// 5. check for existing name or path
	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_TRANSIENT);
	int rc = db_step(stmt);
	if (rc == SQLITE_ROW) {
		const char *existing_path =
		    (const char *)sqlite3_column_text(stmt, 1);
		if (strcmp(existing_path, gitdir))
			err("repository '%s' already exists at: %s", name,
			    existing_path);
		warning("repository '%s' already exists at: %s", name,
			existing_path);
		sqlite3_reset(stmt);
		goto out;
	}
	sqlite3_reset(stmt);

	stmt = stmts[STMT_GET_REPOSITORY_BY_PATH];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, gitdir, -1, SQLITE_TRANSIENT);
	rc = db_step(stmt);
	if (rc == SQLITE_ROW) {
		const char *existing_name =
		    (const char *)sqlite3_column_text(stmt, 1);
		err("repository path '%s' is already registered as '%s'",
		    gitdir, existing_name);
	}
	sqlite3_reset(stmt);

	// 6. insert repository metadata into database
	stmt = stmts[STMT_INSERT_REPOSITORY];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_TRANSIENT);
	sqlite3_bind_text(stmt, 2, gitdir, -1, SQLITE_TRANSIENT);
	sqlite3_bind_text(stmt, 3, head, -1, SQLITE_TRANSIENT);

	rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to add repository: %s", sqlite3_errmsg(conn));
	test_phase(TEST_ADD);
	print_field("added", "%s", name);
	print_field("path", "%s", gitdir);

out:
	free(head);
	free(name);
	free(gitdir);
	free(path);
}

static void
run_remove(const char *name)
{
	const int deletes[] = {
	    STMT_REMOVE_REFS,	 STMT_REMOVE_ANCESTORS,	 STMT_REMOVE_CHANGES,
	    STMT_REMOVE_COMMITS, STMT_DELETE_REPOSITORY,
	};

	db_exec("BEGIN IMMEDIATE");
	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_TRANSIENT);
	if (db_step(stmt) != SQLITE_ROW)
		err("repository not found: %s", name);
	int64_t id = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);

	// Keep paths: it is a shared dictionary.
	uint64_t removed = 0;
	for (size_t i = 0; i < ARRAY_SIZE(deletes); i++) {
		stmt = stmts[deletes[i]];
		sqlite3_reset(stmt);
		sqlite3_bind_int64(stmt, 1, id);
		db_step(stmt);
		removed += sqlite3_changes64(conn);
	}
	db_commit();
	if (removed == 1) // only the registration row
		print_field("removed", "%s", name);
	else
		print_field("removed", "%s (%" PRIu64 " rows)", name, removed);
}

static int64_t
get_commit_id(const char *hash)
{
	sqlite3_stmt *stmt = stmts[STMT_GET_COMMIT_ID];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	sqlite3_bind_text(stmt, 2, hash, -1, SQLITE_TRANSIENT);

	int64_t commit_id = 0;
	int rc = db_step(stmt);
	if (rc == SQLITE_ROW)
		commit_id = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);
	return commit_id;
}

static bool
commit_exists(const char *hash)
{
	return get_commit_id(hash) != 0;
}

static int64_t
insert_commit(const char *hash, const char *parent_hash)
{
	db_batch_begin();
	sqlite3_stmt *stmt = stmts[STMT_INSERT_COMMIT];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, hash, -1, SQLITE_TRANSIENT);
	sqlite3_bind_text(stmt, 2, parent_hash, -1, SQLITE_TRANSIENT);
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
	sqlite3_bind_blob(get_path, 1, digest, PATH_HASH_LEN, SQLITE_TRANSIENT);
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
	sqlite3_bind_blob(insert_path, 1, digest, PATH_HASH_LEN,
			  SQLITE_TRANSIENT);
	rc = sqlite3_step(insert_path);
	if (rc != SQLITE_DONE)
		err("failed to insert path %s: %s", path, sqlite3_errmsg(conn));
	path_id = sqlite3_last_insert_rowid(conn);
	db_batch_check();

cache:
	strmap_put(&path_map, path, (void *)(intptr_t)path_id);
	return path_id;
}

static void
insert_change_row(int64_t commit_id, int64_t path_id, const char *path)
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
insert_changes_for_commit(int64_t commit_id, struct commit *commit)
{
	struct diff_options opt;
	repo_diff_setup(the_repository, &opt);
	opt.flags.recursive = 1;
	opt.detect_rename = 0;
	opt.output_format = DIFF_FORMAT_NO_OUTPUT;
	diff_setup_done(&opt);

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
		insert_change_row(commit_id, path_id, path);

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
			insert_change_row(commit_id, dir_id, dir.buf);
		}
	}

	strbuf_release(&dir);
	strset_clear(&dir_set);
	diff_flush(&opt);
}

// Returns the last commit_id inserted, or 0 if none: commit_id only grows.
// Records the first inserted commit_id in *first_commit_id when still 0.
static int64_t
walk_commit_history(struct commit *commit, int64_t *first_commit_id)
{
	int64_t last_commit_id = 0;
	struct commit_list *stack = NULL;
	commit_list_insert(commit, &stack);

	while (stack) {
		struct commit *c = pop_commit(&stack);
		char hash[GIT_MAX_HEXSZ + 1];
		oid_to_hex_r(hash, &c->object.oid);

		// If this commit is already indexed, skip it and its ancestors.
		if (commit_exists(hash))
			continue;

		if (repo_parse_commit(the_repository, c))
			err("cannot parse commit %s", hash);

		// Record only the first parent in the commits table.
		char parent_buf[GIT_MAX_HEXSZ + 1];
		const char *parent_hash = NULL;
		if (c->parents)
			parent_hash = oid_to_hex_r(
			    parent_buf, &c->parents->item->object.oid);

		int64_t commit_id = insert_commit(hash, parent_hash);
		insert_changes_for_commit(commit_id, c);
		if (!*first_commit_id)
			*first_commit_id = commit_id;
		last_commit_id = commit_id;
		phase_update(phase.count + 1);

		// Walk up through *all* parents.
		for (struct commit_list *p = c->parents; p; p = p->next)
			commit_list_insert(p->item, &stack);
	}
	db_batch_flush();
	return last_commit_id;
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

struct ref_collection {
	struct ref_snapshot *snapshot;
	enum ref_type type;
};

static int
collect_ref(const struct reference *ref, void *cb_data)
{
	struct ref_collection *collection = cb_data;
	struct ref_snapshot *snapshot = collection->snapshot;

	if (!is_utf8(ref->name)) {
		struct strbuf quoted = STRBUF_INIT;
		quote_c_style(ref->name, &quoted, NULL, 0);
		warning("skipping non-UTF-8 ref: %s", quoted.buf);
		strbuf_release(&quoted);
		return 0;
	}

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
	entry->type = collection->type;
	phase_update(snapshot->nr);
	return 0;
}

static void
collect_refs(struct ref_snapshot *snapshot)
{
	phase_begin("refs", "ref", 0);
	struct ref_store *refs = get_main_ref_store(the_repository);
	struct refs_for_each_ref_options opts = {0};
	struct ref_collection collection = {.snapshot = snapshot};

	opts.prefix = "refs/heads/";
	collection.type = REF_BRANCH;
	if (refs_for_each_ref_ext(refs, collect_ref, &collection, &opts))
		err("failed to collect branches");
	size_t branches = snapshot->nr;

	opts.prefix = "refs/tags/";
	collection.type = REF_TAG;
	if (refs_for_each_ref_ext(refs, collect_ref, &collection, &opts))
		err("failed to collect tags");
	size_t tags = snapshot->nr - branches;

	phase_result(branches, "branch");
	phase_result(tags, "tag");
	phase_end(NULL);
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
upsert_ref(const struct ref_entry *ref)
{
	const char *hash = oid_to_hex(&ref->oid);
	int64_t commit_id = get_commit_id(hash);
	if (!commit_id)
		err("ref %s points to unknown commit %s", ref->name, hash);

	// show_name drops the refs/heads/ or refs/tags/ prefix.
	const char *show_name = strchr(ref->name + strlen("refs/"), '/') + 1;

	sqlite3_stmt *stmt = stmts[STMT_UPSERT_REF];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, ref->name, -1, SQLITE_TRANSIENT);
	sqlite3_bind_text(stmt, 2, show_name, -1, SQLITE_TRANSIENT);
	sqlite3_bind_int64(stmt, 3, commit_id);
	sqlite3_bind_int64(stmt, 4, ref->date);
	sqlite3_bind_int64(stmt, 5, ref->type);
	sqlite3_bind_int64(stmt, 6, repository_id);

	int rc = sqlite3_step(stmt);
	if (rc != SQLITE_DONE)
		err("failed to insert ref %s: %s", ref->name,
		    sqlite3_errmsg(conn));
}

static uint64_t
publish_refs(const struct ref_snapshot *snapshot, int64_t published_commit_id,
	     time_t synced_at)
{
	db_batch_flush();
	db_exec("BEGIN IMMEDIATE");

	phase_status("marking refs");
	sqlite3_stmt *stmt = stmts[STMT_UPDATE_REFS_DIRTY];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to mark refs dirty: %s", sqlite3_errmsg(conn));
	phase_status(NULL);

	// Upsert clears is_dirty for each live ref.
	for (size_t i = 0; i < snapshot->nr; i++) {
		upsert_ref(&snapshot->items[i]);
		phase_update(i + 1);
	}

	phase_status("deleting refs");
	stmt = stmts[STMT_DELETE_DIRTY_REFS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to delete dirty refs: %s", sqlite3_errmsg(conn));
	uint64_t deleted = sqlite3_changes64(conn);
	phase_status(NULL);

	stmt = stmts[STMT_UPDATE_PUBLISHED];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	sqlite3_bind_int64(stmt, 2, published_commit_id);
	sqlite3_bind_int64(stmt, 3, synced_at);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to update published commit: %s",
		    sqlite3_errmsg(conn));
	test_phase(TEST_PUBLISH);

	db_commit();
	return deleted;
}

static uint64_t
discard_rows(int statement, int64_t published_commit_id, const char *status)
{
	phase_status(status);
	sqlite3_stmt *stmt = stmts[statement];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	sqlite3_bind_int64(stmt, 2, published_commit_id);
	if (sqlite3_step(stmt) != SQLITE_DONE)
		err("failed to discard unpublished rows: %s",
		    sqlite3_errmsg(conn));
	uint64_t rows = sqlite3_changes64(conn);
	phase_update(phase.count + rows);
	phase_status(NULL);
	return rows;
}

static void
discard_unpublished(int64_t published_commit_id)
{
	phase_begin("discard", "row", 0);

	db_exec("BEGIN IMMEDIATE");

	// Delete commits last: the other queries depend on them.
	uint64_t ancestors = discard_rows(
	    STMT_DISCARD_ANCESTORS, published_commit_id, "deleting ancestors");
	uint64_t changes = discard_rows(
	    STMT_DISCARD_CHANGES, published_commit_id, "deleting changes");
	uint64_t commits = discard_rows(
	    STMT_DISCARD_COMMITS, published_commit_id, "deleting commits");

	db_commit();

	if (!phase.count) {
		phase_release();
		return;
	}
	phase_result(commits, "commit");
	phase_result(changes, "change");
	phase_result(ancestors, "ancestor");
	phase_end(NULL);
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
	uint32_t pending_depths; // commits with NULL first_depth at load time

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
backfill_first_depths(struct backfill_index *idx)
{
	struct local_index_stack trail = {0};

	for (uint32_t i = 0; i < idx->num_commits; i++) {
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
			phase_update(phase.count + 1);
			depth++;
		}
	}

	db_batch_flush();
	free(trail.items);
}

struct backfill_hashes {
	unsigned char *commit_hashes;
	unsigned char *parent_hashes;
	uint8_t *has_parent;
	size_t alloc;
};

static void
backfill_hashes_clear(struct backfill_hashes *h)
{
	FREE_AND_NULL(h->commit_hashes);
	FREE_AND_NULL(h->parent_hashes);
	FREE_AND_NULL(h->has_parent);
	h->alloc = 0;
}

static void
backfill_hashes_grow(struct backfill_hashes *h, size_t needed)
{
	if (needed <= h->alloc)
		return;

	size_t old_bits = (h->alloc + 7) / 8;
	h->alloc = h->alloc ? alloc_nr(h->alloc) : 0;
	if (h->alloc < needed)
		h->alloc = needed;
	REALLOC_ARRAY(h->commit_hashes, st_mult(h->alloc, oid_rawsz));
	REALLOC_ARRAY(h->parent_hashes, st_mult(h->alloc, oid_rawsz));
	size_t new_bits = (h->alloc + 7) / 8;
	REALLOC_ARRAY(h->has_parent, new_bits);
	if (new_bits > old_bits)
		memset(h->has_parent + old_bits, 0, new_bits - old_bits);
}

static void
decode_oid(unsigned char *dst, const char *hex)
{
	if (hex_to_bytes(dst, hex, oid_rawsz) < 0)
		err("invalid hash: %s", hex);
}

static uint64_t
count_repo_commits(void)
{
	sqlite3_stmt *stmt = stmts[STMT_BACKFILL_COUNT_COMMITS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);
	uint64_t count = 0;
	if (db_step(stmt) == SQLITE_ROW) {
		int64_t n = sqlite3_column_int64(stmt, 0);
		if (n > 0)
			count = (uint64_t)n;
	}
	sqlite3_reset(stmt);
	return count;
}

static size_t
oid_slot(const uint32_t *slots, size_t mask, const unsigned char *hashes,
	 const unsigned char *key)
{
	uint64_t h;
	memcpy(&h, key, sizeof(h));
	size_t i = (size_t)h & mask;
	while (slots[i] != 0) {
		uint32_t idx = slots[i] - 1;
		const unsigned char *entry = hashes + (size_t)idx * oid_rawsz;
		if (!memcmp(entry, key, oid_rawsz))
			return i;
		i = (i + 1) & mask;
	}
	return i;
}

static void
load_backfill_commits(struct backfill_index *idx,
		      struct backfill_hashes *hashes)
{
	phase_status("counting");
	uint64_t count = count_repo_commits();
	phase_status(NULL);
	if (count >= UINT32_MAX)
		err("backfill index reached UINT32_MAX commits");
	size_t expected = (size_t)count;

	sqlite3_stmt *stmt = stmts[STMT_BACKFILL_LOAD_COMMITS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, repository_id);

	int64_t *commit_ids = NULL;
	size_t commit_ids_alloc = 0;
	size_t first_depth_alloc = 0;
	uint32_t num = 0; // local index, starts at 0

	if (expected > 0) {
		ALLOC_ARRAY(commit_ids, expected);
		ALLOC_ARRAY(idx->first_depth, expected);
		commit_ids_alloc = expected;
		first_depth_alloc = expected;
		backfill_hashes_grow(hashes, expected);
	}

	while (db_step(stmt) == SQLITE_ROW) {
		ALLOC_GROW(commit_ids, num + 1, commit_ids_alloc);
		ALLOC_GROW(idx->first_depth, num + 1, first_depth_alloc);
		backfill_hashes_grow(hashes, (size_t)num + 1);

		commit_ids[num] = sqlite3_column_int64(stmt, 0);

		size_t offset = (size_t)num * oid_rawsz;
		const char *commit_hex =
		    (const char *)sqlite3_column_text(stmt, 1);
		decode_oid(hashes->commit_hashes + offset, commit_hex);

		if (sqlite3_column_type(stmt, 2) != SQLITE_NULL) {
			const char *parent_hex =
			    (const char *)sqlite3_column_text(stmt, 2);
			decode_oid(hashes->parent_hashes + offset, parent_hex);
			hashes->has_parent[num / 8] |= 1u << (num % 8);
		}

		if (sqlite3_column_type(stmt, 3) == SQLITE_NULL) {
			idx->first_depth[num] = UINT32_MAX;
			idx->pending_depths++;
		} else {
			idx->first_depth[num] = sqlite3_column_int64(stmt, 3);
		}

		num++;
		phase_update(num);
	}
	sqlite3_reset(stmt);

	REALLOC_ARRAY(commit_ids, num);
	REALLOC_ARRAY(idx->first_depth, num);

	idx->commit_ids = commit_ids;
	idx->num_commits = num;
}

static void
build_backfill_idmap(struct backfill_index *idx)
{
	idmap_init(&idx->idmap, idx->num_commits);
	for (uint32_t i = 0; i < idx->num_commits; i++) {
		idmap_put(&idx->idmap, idx->commit_ids[i], i);
		phase_poll(i);
	}
}

static void
build_parent_locals(struct backfill_index *idx,
		    const struct backfill_hashes *hashes)
{
	uint32_t num = idx->num_commits;
	size_t cap = 32;
	while (cap < (size_t)num + (size_t)num / 2)
		cap *= 2;
	size_t mask = cap - 1;

	uint32_t *hash_slots = NULL;
	CALLOC_ARRAY(hash_slots, cap);
	for (uint32_t i = 0; i < num; i++) {
		const unsigned char *key =
		    hashes->commit_hashes + (size_t)i * oid_rawsz;
		size_t s =
		    oid_slot(hash_slots, mask, hashes->commit_hashes, key);
		hash_slots[s] = i + 1;
		phase_poll(i);
	}

	CALLOC_ARRAY(idx->parent_local, num);
	for (uint32_t i = 0; i < num; i++) {
		idx->parent_local[i] = UINT32_MAX;
		if (!(hashes->has_parent[i / 8] & (1u << (i % 8))))
			continue;
		const unsigned char *key =
		    hashes->parent_hashes + (size_t)i * oid_rawsz;
		size_t s =
		    oid_slot(hash_slots, mask, hashes->commit_hashes, key);
		if (hash_slots[s] == 0)
			err("parent commit not found for commit %" PRId64,
			    idx->commit_ids[i]);
		idx->parent_local[i] = hash_slots[s] - 1;
		phase_poll(i);
	}

	free(hash_slots);
}

static struct backfill_index *
build_backfill_index(void)
{
	struct backfill_index *idx = xcalloc(1, sizeof(*idx));
	struct backfill_hashes hashes = {0};

	load_backfill_commits(idx, &hashes);
	if (idx->num_commits == 0) {
		backfill_hashes_clear(&hashes);
		backfill_index_free(idx);
		return NULL;
	}

	phase_status("building index");
	build_parent_locals(idx, &hashes);
	backfill_hashes_clear(&hashes);

	build_backfill_idmap(idx);
	phase_status(NULL);
	return idx;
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

static size_t
backfill_one_path(int64_t path_id, int64_t published_commit_id,
		  const struct backfill_index *idx, struct backfill_buf *buf)
{
	sqlite3_stmt *get_commits = stmts[STMT_BACKFILL_PATH_COMMITS];

	memset(buf->bitmap, 0, buf->bitmap_size);
	size_t pending_count = 0;
	uint32_t min_depth = UINT32_MAX;

	// Build bitmap of all commits that touched this path in this
	// repository, and collect pending commit_ids that need updating.
	sqlite3_reset(get_commits);
	sqlite3_bind_int64(get_commits, 1, path_id);
	sqlite3_bind_int64(get_commits, 2, repository_id);
	sqlite3_bind_int64(get_commits, 3, published_commit_id);
	while (db_step(get_commits) == SQLITE_ROW) {
		int64_t commit_id = sqlite3_column_int64(get_commits, 0);
		int need_update = sqlite3_column_int(get_commits, 1);

		uint32_t commit_local = idmap_get(&idx->idmap, commit_id);
		if (commit_local == UINT32_MAX)
			err("commit %" PRId64 " not found in backfill index",
			    commit_id);

		buf->bitmap[commit_local / 8] |= 1u << (commit_local % 8);
		if (idx->first_depth[commit_local] < min_depth)
			min_depth = idx->first_depth[commit_local];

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

		// Depth drops by one per step: nothing below min_depth is set.
		uint32_t ancestor = idx->parent_local[curr];
		while (ancestor != UINT32_MAX &&
		       idx->first_depth[ancestor] >= min_depth) {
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
	return pending_count;
}

static void
backfill_repository(int64_t published_commit_id, int64_t first_commit_id)
{
	uint64_t path_total = 0;

	phase_begin("bf.load", "commit", 0);
	struct backfill_index *idx = build_backfill_index();
	phase_end(NULL);
	if (!idx)
		return;

	phase_begin("bf.depths", "depth", idx->pending_depths);
	if (idx->pending_depths)
		backfill_first_depths(idx);
	phase_end("updated");
	test_phase(TEST_BACKFILL);

	// List paths with at least one unfilled change in this repository.
	// Read them all first: an open cursor would pin the WAL (db_step).
	int64_t *path_ids = NULL;
	size_t path_ids_alloc = 0;
	phase_begin("bf.list", "path", 0);
	phase_status("scanning");
	sqlite3_stmt *list_paths = stmts[STMT_BACKFILL_LIST_PATHS];
	sqlite3_reset(list_paths);
	sqlite3_bind_int64(list_paths, 1, repository_id);
	sqlite3_bind_int64(list_paths, 2, first_commit_id);
	while (db_step(list_paths) == SQLITE_ROW) {
		ALLOC_GROW(path_ids, path_total + 1, path_ids_alloc);
		path_ids[path_total++] = sqlite3_column_int64(list_paths, 0);
		phase_update(path_total);
	}
	phase_status(NULL);
	phase_end(NULL);
	if (!path_total) {
		free(path_ids);
		backfill_index_free(idx);
		return;
	}

	phase_begin("bf.paths", "path", path_total);

	size_t bitmap_size = (idx->num_commits + 7) / 8;
	struct backfill_buf buf = {
	    .bitmap = NULL,
	    .bitmap_size = bitmap_size,
	    .pending = NULL,
	    .pending_cap = 0,
	};
	CALLOC_ARRAY(buf.bitmap, bitmap_size);

	uint64_t changes_updated = 0;
	phase_status("backfilling");
	for (size_t i = 0; i < path_total; i++) {
		changes_updated += backfill_one_path(
		    path_ids[i], published_commit_id, idx, &buf);
		phase_update(i + 1);
	}
	db_batch_flush();
	phase_status(NULL);
	phase_result(changes_updated, "change");
	phase_end("updated");

	free(path_ids);
	free(buf.pending);
	free(buf.bitmap);
	backfill_index_free(idx);
}

static void
run_sync(const char *database, const char *name)
{
	wal = (struct wal_stats){0};
	struct sync_sample start = sample_sync(database);
	time_t started_at = time(NULL);

	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_TRANSIENT);

	int rc = db_step(stmt);
	if (rc != SQLITE_ROW)
		err("repository not found: %s", name);

	repository_id = sqlite3_column_int64(stmt, 0);
	char *gitdir = xstrdup((const char *)sqlite3_column_text(stmt, 1));
	int64_t published_commit_id = sqlite3_column_int64(stmt, 2); // NULL: 0
	sqlite3_reset(stmt);

	char started[64];
	struct tm tm; // local time
	strftime(started, sizeof(started), "%Y-%m-%d %H:%M:%S %z",
		 localtime_r(&started_at, &tm));
	print_field("started", "%s", started);
	print_field("name", "%s", name);
	print_field("path", "%s", gitdir);

	discard_unpublished(published_commit_id);

	if (repo_init(the_repository, gitdir, NULL) < 0)
		err("cannot initialize repository: %s", gitdir);
	oid_rawsz = the_repository->hash_algo->rawsz;

	// Do not cache the raw commit object buffers; we only need parsed
	// metadata.
	save_commit_buffer = 0;

	// Initialize on-demand cache for path lookups.
	strmap_init(&path_map);

	time_t synced_at = time(NULL);
	struct ref_snapshot snapshot = {0};
	collect_refs(&snapshot);

	// Walk each ref's history, inserting commits and changes as we go.
	phase_begin("walk", "new commit", 0);
	int64_t first_commit_id = 0;
	int64_t last_commit_id = 0;
	phase_status("walking");
	for (size_t i = 0; i < snapshot.nr; i++) {
		struct commit *commit =
		    lookup_commit(the_repository, &snapshot.items[i].oid);
		int64_t last = walk_commit_history(commit, &first_commit_id);
		if (last)
			last_commit_id = last; // later walks insert larger ids
	}
	phase_status(NULL);
	phase_end(NULL);

	strmap_clear(&path_map, 0);
	free(gitdir);
	repo_clear(the_repository);

	if (last_commit_id) {
		test_phase(TEST_WALK);
		backfill_repository(published_commit_id, first_commit_id);
		published_commit_id = last_commit_id;
	}

	phase_begin("publish", "ref", snapshot.nr);
	uint64_t deleted_refs =
	    publish_refs(&snapshot, published_commit_id, synced_at);
	if (deleted_refs) {
		phase_result(snapshot.nr, "ref");
		phase_result(deleted_refs, NULL);
		phase_end("deleted");
	} else {
		phase_end(NULL);
	}

	if (show_progress && is_foreground_stderr())
		emit_progress("wal", "checkpointing");
	int checkpoint_rc =
	    db_checkpoint(conn, NULL, SQLITE_CHECKPOINT_TRUNCATE);
	struct sync_sample end = sample_sync(database);
	print_wal_stats(checkpoint_rc);
	uint64_t total = end.wall - start.wall;
	uint64_t cpu = end.cpu - start.cpu;
	off_t delta = end.db_size - start.db_size;

	struct strbuf db = STRBUF_INIT;
	add_size(&db, end.db_size, false);
	strbuf_addstr(&db, " (");
	add_size(&db, delta, true);
	strbuf_addstr(&db, "), ");
	add_size(&db, end.written - start.written, false);
	strbuf_addstr(&db, " written");

	struct strbuf peak = STRBUF_INIT;
	add_size(&peak, end.peak_rss, false);

	print_field("database", "%s", db.buf);

	// Off-CPU includes both I/O and scheduler delays.
	uint64_t off_cpu = total > cpu ? total - cpu : 0;
	print_field("usage", "sync %.2fs, cpu %.2fs, off-cpu %.2fs, peak %s",
		    seconds(total), seconds(cpu), seconds(off_cpu), peak.buf);

	strbuf_release(&db);
	strbuf_release(&peak);
	ref_snapshot_clear(&snapshot);
}

static void
run_status(const char *name)
{
	db_exec("BEGIN DEFERRED");

	sqlite3_stmt *stmt = stmts[STMT_GET_REPOSITORY_BY_NAME];
	sqlite3_reset(stmt);
	sqlite3_bind_text(stmt, 1, name, -1, SQLITE_TRANSIENT);

	int rc = db_step(stmt);
	if (rc != SQLITE_ROW)
		err("repository not found: %s", name);

	int64_t id = sqlite3_column_int64(stmt, 0);
	char *path = xstrdup((const char *)sqlite3_column_text(stmt, 1));
	int64_t published_commit_id = sqlite3_column_int64(stmt, 2); // NULL: 0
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
	sqlite3_bind_int64(stmt, 1, id);
	sqlite3_bind_int64(stmt, 2, published_commit_id);
	if (db_step(stmt) == SQLITE_ROW)
		commits = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);

	stmt = stmts[STMT_STATUS_CHANGE_COUNT];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, id);
	sqlite3_bind_int64(stmt, 2, published_commit_id);
	if (db_step(stmt) == SQLITE_ROW)
		changes = sqlite3_column_int64(stmt, 0);
	sqlite3_reset(stmt);

	stmt = stmts[STMT_STATUS_REF_COUNTS];
	sqlite3_reset(stmt);
	sqlite3_bind_int64(stmt, 1, id);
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
			err("unexpected ref_type: %d", ref_type);
		}
	}
	sqlite3_reset(stmt);

	db_exec("COMMIT");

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
	unsigned mode = 0;
	int modes = 0;

	git_warning = get_warn_routine();
	git_error = get_error_routine();
	set_warn_routine(report_warning);
	set_error_routine(report_error);
	set_die_routine(report_die);

	while ((i = getopt(argc, argv, "a:t:srlhv")) != -1) {
		switch (i) {
		case 'a':
			path = optarg;
			mode |= MODE_ADD;
			modes++;
			break;
		case 't':
			database = optarg;
			break;
		case 's':
			mode |= MODE_STATUS;
			modes++;
			break;
		case 'r':
			mode |= MODE_REMOVE;
			modes++;
			break;
		case 'l':
			mode |= MODE_LIST;
			modes++;
			break;
		case 'v':
			printf("view-index %s (libgit.a %s)\n", GITVIEW_VERSION,
			       git_version_string);
			return 0;
		case 'h':
			print_usage(stdout, argv[0]);
			return 0;
		default:
			print_usage(stderr, argv[0]);
			return 1;
		}
	}

	if (modes > 1)
		err("only one mode option may be given");
	if (!mode)
		mode = MODE_SYNC;

	if (database == NULL)
		database = getenv("VIEW_DATABASE");
	if (!database || !*database)
		err("database path not specified");

	if (mode & (MODE_ADD | MODE_LIST)) {
		if (argv[optind] != NULL)
			err("-a and -l do not take NAME");
	} else {
		if (argv[optind] == NULL || argv[optind + 1] != NULL)
			err("exactly one NAME required");
		name = argv[optind];
	}

	const char *term = getenv("TERM");
	show_progress =
	    isatty(STDERR_FILENO) && (!term || strcmp(term, "dumb"));

	if (mode & (MODE_SYNC | MODE_ADD | MODE_REMOVE))
		lock_database(database);
	conn = db_open(database);

	switch (mode) {
	case MODE_LIST:
		run_list();
		break;
	case MODE_ADD:
		run_add(path);
		break;
	case MODE_REMOVE:
		run_remove(name);
		break;
	case MODE_STATUS:
		run_status(name);
		break;
	case MODE_SYNC:
		run_sync(database, name);
		break;
	}
	test_finish();
	if (mode & (MODE_ADD | MODE_REMOVE))
		db_checkpoint(conn, NULL, SQLITE_CHECKPOINT_TRUNCATE);
	db_close();
	unlock_database();
	return 0;
}
