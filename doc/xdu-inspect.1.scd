xdu-inspect(1)

# NAME

xdu-inspect - describe a file metadata index

# SYNOPSIS

*xdu-inspect* \[*-i* _DIR_] \[*--partitions*] \[*--scan*] \[*-f* table|json]

# DESCRIPTION

*xdu-inspect* reports what an index built by *xdu*(1) holds and whether the
other tools will read it: the crawl root, when it was indexed and by which
xdu, the file count, what the crawl skipped, the settings it ran with, how
fresh each partition is, and what the index costs on disk.

Everything but *--scan* comes from the completion marker, the manifest and
the Parquet footers, so it reads no file rows and answers in about a second
for an index of any size. The readers refuse an index whose marker states no
format they read, and warn on one with no marker; *xdu-inspect* reports on
those too, and its exit status gives the verdict.

The summary has these lines:

*Status*
	complete, when the readers accept the index; incomplete, when it has no
	completion marker, because the crawl failed, is still running, or predates
	the marker; or unversioned or unsupported, when the readers refuse it.

*Root*
	The directory that was crawled, from the manifest. An S3 index, or a
	local one written before manifests existed, records none, and *--scan*
	finds it from the paths.

*Indexed*, *Written by*
	When the last run finished, and the xdu release and index format (flat or
	nested) that wrote it.

*Files*
	The files the index holds, summed from the row counts in every chunk's
	footer, and the number of partitions.

*Last run*, *Skipped*
	The files and bytes the completion marker records, and the errors
	tolerated under *--allow-errors*, the files that vanished during the
	crawl, and the paths that were not valid UTF-8. The marker describes the
	last run only: a *--partition* run rewrites it with that run's counts, and
	a note says so when the two file counts differ.

*Size mode*, *Split*, *Snapshots*, *Permissions*
	The crawl's settings from the manifest: disk usage or apparent size,
	the split points, the snapshot directories skipped, and whether
	partition directories mirror their sources' group access.

*Written*
	The span of the chunks' modification times. Partitions refreshed by
	separate *--partition* runs widen it; *--partitions* shows each one.

*Index size*
	The bytes of every chunk, the chunk count, and the size per million
	files.

A partition directory the reader cannot open is left out of the counts,
and a note says how many were.

# OPTIONS

*-i*, *--index* _DIR_
	Path to the Parquet index directory, or s3://_BUCKET_/_PREFIX_ for an index
	built into an S3 bucket, read as *xdu-find*(1) reads one. Required. See
	also *XDU_INDEX* in _ENVIRONMENT_.

*--partitions*
	Add a table with one row per partition: its files, chunks, size on disk,
	and when its newest chunk was written.

*--scan*
	Also read the rows: the total bytes, the number of distinct owners and
	groups, the range of modification times, and the newest change time. It
	reads the path column only when no manifest records the root. This is a
	pass over the whole index, a minute or more on hundreds of millions of
	files.

*-f*, *--format* table|json
	Labelled lines with human-readable sizes and UTC times (the default), or
	one JSON object with raw values: bytes, and times in epoch seconds.

*-h*, *--help*
	Print help information.

*-V*, *--version*
	Print version information.

# EXIT STATUS

0 for a complete index the readers accept, including one that records
tolerated errors; 1 for an index they refuse or warn is incomplete; 2 when the
index cannot be inspected, or for an argument that cannot be parsed.

# ENVIRONMENT

*XDU_INDEX*
	Default index if *-i* is not specified.

*XDU_MEMORY_LIMIT*
	The memory DuckDB may hold before it spills to disk, as a size such as
	16G. Unset, it is 80% of the smaller of physical memory and the lowest
	memory limit on the process's cgroup or its ancestors, such as a Slurm
	job's.

*XDU_TEMP_DIR*
	The directory DuckDB spills into past that limit, in place of *TMPDIR*,
	else /tmp. Each process spills into its own xdu-PID.tmp below it, made at
	the first spill and removed when the query ends.

*XDU_THREADS*
	The number of DuckDB worker threads. Unset, one for each CPU the process
	may run on.

# EXAMPLES

Check an index before a job uses it:

	xdu-inspect -i /index/project > /dev/null || echo "index not usable"

Partitions, least recently written first:

```
xdu-inspect -i /index/project --partitions -f json |
  jq -r '.partition_list | sort_by(.written)[] | [.partition, .written] | @tsv'
```

# SEE ALSO

*xdu*(1), *xdu-find*(1), *xdu-query*(1), *xdu-report*(1), *xdu-du*(1)
