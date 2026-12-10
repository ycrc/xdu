xdu-report(1)

# NAME

xdu-report - summarize a file metadata index by extension, owner and age

# SYNOPSIS

*xdu-report* *ext* \[_OPTIONS_]

*xdu-report* *owner* \[*--by* user|group|user,group] \[_OPTIONS_]

*xdu-report* *age* \[*--buckets* _DAYS_,...] \[_OPTIONS_]

*xdu-report* *cold* _DAYS_ \[*--max-depth* _N_] \[_OPTIONS_]

*xdu-report* *open* \[_OPTIONS_]

# DESCRIPTION

*xdu-report* answers questions about where the space in a tree goes, from a
Parquet index built by *xdu*(1). Each report is one query over the index,
printed largest first as a table, CSV or JSON. Sizes are those the index
recorded: disk usage, or apparent sizes when the index was built with
*--apparent-size*.

A partition directory the reader cannot open, such as one restricted to
another group by *xdu --mirror-permissions*, is left out of every report, and
a note on standard error counts the directories left out. A *-u* naming one is
an error. Root, reading every partition, reports on the whole index.

# REPORTS

*ext*
	Usage by file extension: files, bytes, share of the bytes reported and mean
	size. The extension is lowercased. A compression suffix (gz, bgz, bz2, xz,
	zst, lz4, z) keeps the short extension before it, so reads.fastq.gz counts as
	fastq.gz. A name with no dot, a dotfile such as .bashrc, and a suffix that
	does not look like a type count as (none): one longer than 12 characters,
	holding anything but letters, digits, \_, + and -, or 8 or more hex digits,
	which is a hash.

*owner*
	Usage per user, per group, or per user and group pair (*--by*), with the
	newest *--time* of each. An id the user database cannot name prints as a
	number, often an account that no longer exists.

*age*
	Usage per age bucket of the *--time* field, every bucket printed, empty ones
	included, with a cumulative share from the newest. *--buckets* 30,90 makes
	three buckets: under 30 days, 30 to 90, and 90 or more. A time in the future
	counts as age 0.

*cold* _DAYS_
	The highest directories whose every file has its *--time* older than _DAYS_,
	down to *--max-depth* levels below the crawl root (default 4), largest
	first. A directory is listed when it is cold and its parent is not, so a
	cold subtree appears once, at its top. Each row names the user owning most
	of its bytes, that user's share, and the group of those files. The index
	holds files only: a directory with no files below it is never listed, and
	one recent file keeps every directory above it from being cold. With
	*--min-share* a directory is cold when that fraction of its bytes is in
	files older than _DAYS_, and each row adds the cold share; a cold subtree
	is still listed once, at its highest cold directory. Takes a local index.

*open*
	Files any user can read, per top-level directory, largest first: the file
	grants others read, and every directory from the crawl root down to it
	grants others search, which reaching a file by its path takes. Each row
	gives the files and bytes readable, and their share of that directory's
	files and bytes; a last line gives the totals. A file directly in the crawl
	root is listed under a directory named for it, a single dot. The
	directory modes come from the directory summaries, so *open* needs an index
	whose summaries record them, written by a full run of an *xdu* that does,
	and refuses any other. A directory whose mode was not recorded counts as
	closed. Directories above the crawl root are not checked, and access
	control lists are not consulted: the answer is what the permission bits
	alone grant. Takes a local index.

# OPTIONS

The options are accepted before or after the report name.

*-i*, *--index* _DIR_
	Path to the Parquet index directory, or s3://_BUCKET_/_PREFIX_ for an index
	built into an S3 bucket, read as *xdu-find*(1) reads one. Required. See
	also *XDU_INDEX* in _ENVIRONMENT_.

*-u*, *--partition* _NAME_
	Restrict to one partition: a top-level subdirectory name, or the path of a
	nested partition such as projects/big. The partitions nested below it are
	included.

*-p*, *--pattern* _PATTERN_
	Count only paths matching this glob, such as '\*.bam'. With *--regex*, a
	regular expression.

*--regex*
	Interpret *--pattern* as a regular expression.

*--min-size* _SIZE_, *--max-size* _SIZE_
	Count only files of at least, or at most, this size (1K, 10M, 1G).

*--owner* _USER_, *--group* _GROUP_
	Count only files owned by this user or group, by name or number.

*--time* atime|mtime|ctime
	The time *age* buckets by, *cold* judges by, and *owner* reports as newest.
	Default mtime. Check that atime means something on the filesystem before
	relying on it: a backup or migration that reads every file resets it for
	the whole tree.

*-n*, *--top* _N_
	Print the first _N_ rows (default 20); 0 prints all. *age* always prints
	every bucket.

*-f*, *--format* table|csv|json
	Aligned columns with human-readable sizes and dates (the default), or CSV
	with a header row, or one JSON array of objects. CSV and JSON carry raw
	values: bytes, epoch seconds, and shares as fractions.

*--by* user|group|user,group
	For *owner*, what to group by. Default user.

*--buckets* _DAYS_,...
	For *age*, the bucket edges in days, positive and strictly ascending.
	Default 30,90,180,365,730,1095.

*--max-depth* _N_
	For *cold*, the deepest directory level considered. Default 4.

*--min-share* _F_
	For *cold*, the fraction of a directory's bytes, above 0 and at most 1,
	that must be in files older than _DAYS_. Without it every file must be.
	A directory holding only empty files has no share and is not listed.

*-h*, *--help*
	Print help information.

*-V*, *--version*
	Print version information.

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

The 30 extensions using the most space:

	xdu-report ext -i /index/project -n 30

Usage per group, and per user within each group, as CSV:

	xdu-report owner -i /index/project --by group
	xdu-report owner -i /index/project --by user,group -f csv > usage.csv

How old one project's data is:

	xdu-report age -i /index/project -u alice --buckets 90,365,1095

Directories nothing has modified in two years, three levels deep:

	xdu-report cold 730 -i /index/project --max-depth 3

Directories with 99% of their bytes unread for two years, six levels deep:

	xdu-report cold 730 -i /index/project --time atime --max-depth 6 --min-share 0.99

Files anyone on the system can read, for every top-level directory:

	xdu-report open -i /index/project -n 0

# SEE ALSO

*xdu*(1), *xdu-find*(1), *xdu-query*(1), *xdu-inspect*(1), *xdu-du*(1), *xdu-view*(1)
