# Apply to a clean database (including an empty, registered repository),
# never to a deliberately paused writer with unfinished rows above the mark.
assert_clean() {
	local db=$1
	run sqlite3 -readonly "$db" "
		PRAGMA integrity_check;
		PRAGMA journal_mode;
		SELECT 'bad repository'
		     , repository_name
		  FROM repositories
		 WHERE substr(repository_path, 1, 1) != '/'
		    OR (synced_at IS NULL) != (published_commit_id IS NULL);
		SELECT 'unpublished commit'
		     , c.commit_id
		  FROM commits AS c
		  LEFT JOIN repositories AS r
		 USING (repository_id)
		 WHERE c.commit_id > COALESCE(r.published_commit_id, 0)
		    OR c.first_depth IS NULL;
		SELECT 'duplicate'
		     , commit_hash
		  FROM commits
		 GROUP BY repository_id
		        , commit_hash
		HAVING COUNT(*) != 1;
		SELECT 'bad parent/depth'
		     , c.commit_hash
		  FROM commits AS c
		  LEFT JOIN commits AS p
		    ON p.commit_hash = c.parent_hash
		   AND p.repository_id = c.repository_id
		 WHERE CASE
		       WHEN c.parent_hash IS NULL THEN c.first_depth != 0
		       ELSE c.first_depth IS NOT p.first_depth + 1
		       END;
		SELECT 'bad jump'
		     , a.commit_id
		  FROM ancestors AS a
		  LEFT JOIN commits AS c
		 USING (commit_id)
		  LEFT JOIN commits AS p
		    ON p.commit_id = a.ancestor_id
		 WHERE c.commit_id IS NULL
		    OR p.commit_id IS NULL
		    OR c.repository_id != p.repository_id
		    OR c.first_depth - p.first_depth != (1 << a.exponent)
		    OR (c.first_depth & ((1 << a.exponent) - 1)) != 0;
		SELECT 'bad change'
		     , x.commit_id
		  FROM changes AS x
		  LEFT JOIN paths
		 USING (path_id)
		  LEFT JOIN commits AS c
		 USING (commit_id, repository_id)
		  LEFT JOIN commits AS p
		    ON p.commit_id = x.last_commit_id
		 WHERE c.commit_id IS NULL
		    OR paths.hash IS NULL
		    OR x.first_depth IS NOT c.first_depth
		    OR p.repository_id IS NOT x.repository_id;
		SELECT 'bad ref'
		     , r.full_name
		  FROM refs AS r
		  LEFT JOIN commits AS c
		 USING (commit_id, repository_id)
		 WHERE c.commit_id IS NULL
		    OR is_dirty IS NOT NULL
		    OR ref_type NOT IN (0, 1)
		    OR full_name != (
		       CASE ref_type
		       WHEN 0 THEN 'refs/heads/'
		       ELSE 'refs/tags/'
		       END || show_name
		       );"
	assert_success
	assert_output $'ok\nwal'
}
