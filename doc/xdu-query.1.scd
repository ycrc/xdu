xdu-query(1)

# NAME

xdu-query - filter, group and aggregate a file metadata index

# SYNOPSIS

*xdu-query* \[_FILTERS_] \[*-g* _KEYS_] \[*-s* _COLUMNS_]
\[*--having* '_EXPR_ _FILTER_'] \[*--sort* _KEYS_] \[*-l* _N_] \[*--total*]
\[_OPTIONS_]

# DESCRIPTION

*xdu-query* answers questions over a Parquet index built by *xdu*(1): it
filters files on any column, groups them by keys, and aggregates each group,
as an SQL *SELECT ... WHERE ... GROUP BY ... HAVING ... ORDER BY* would. Each
query is one statement over the index, and DuckDB reads only the columns the
query names, so one that never names the path reads a few integer columns.

It works in three ways, chosen by the arguments:

*Listing*
	With no *--group-by* and no aggregate in *--select*: one row per matching
	file, as *xdu-find*(1) lists them, sorted by path unless *--sort* says
	otherwise. The default column is path.

*Whole-result aggregate*
	With an aggregate in *--select* and no *--group-by*: one row over every
	matching file, such as -s 'count(),sum(size),median(size)'.

*Grouped*
	With *--group-by*: one row per distinct key. Every *--select* column must
	be a key or an aggregate. The default columns are the keys, count() and
	sum(size), and the default order is the first aggregate of sizes, else
	the first aggregate, largest first.

Sizes are those the index recorded: disk usage, or apparent sizes when the
index was built with *--apparent-size*. Times print and parse in UTC.

A partition directory the reader cannot open, such as one restricted to
another group by *xdu --mirror-permissions*, is left out, and a note on
standard error counts the directories left out. A *-u* naming one is an
error.

# FILTERS

Every filter flag names a column and may be repeated; all filters must hold.
A value is one of:

_OP_:_VALUE_
	A comparison, where _OP_ is eq, ne, gt, ge, lt or le. eq and ne take a
	comma list.

_A_.._B_
	A range: at least _A_ and under _B_. Either end may be left out, as in
	1G.. or ..4K.

_VALUE_,_VALUE_...
	Any of these values.

not:_FILTER_
	The filter negated, as in not:0 or not:gt:1G.

Sizes take K, M, G and T, powers of 1024, in either case.

*--size* _FILTER_
	File size, such as gt:10G or 1G..10G.

*--uid*, *--owner* _FILTER_
	Owner, by name or number: alice,bob or not:root.

*--gid*, *--group* _FILTER_
	Group, by name or number.

*--mode* _FILTER_
	Permission bits as *xdu-find*(1) reads them: 644 matches exactly, /002
	when any listed bit is set, &4000 when all are. not: applies.

*--atime*, *--mtime*, *--ctime* _FILTER_
	A time. gt and lt are refused here, since "greater than 30 days" reads
	both as newer and as older. Instead:

	older:_AGE_ - last changed more than _AGE_ ago++
newer:_AGE_ - within the last _AGE_++
before:_DATE_ - before that instant++
after:_DATE_ - at or after it++
_DATE_.._DATE_ - in that interval

	_AGE_ is a number with h, d, w or y (365 days); a bare number is days.
	_DATE_ is YYYY-MM-DD, YYYY-MM-DDTHH:MM or YYYY-MM-DDTHH:MM:SS, in UTC.
	Ages are measured from one instant taken when the command starts.

*--ext* _FILTER_
	The extension as the ext key classifies it, as a comma list: fastq.gz,bam
	or not:(none).

*-p*, *--pattern* _PATTERN_
	Only paths matching this glob, such as '\*.bam'. With *--regex*, a
	regular expression.

*--regex*
	Interpret *--pattern* as a regular expression.

*-u*, *--partition* _NAME_
	Restrict to one partition: a top-level subdirectory name, or the path of a
	nested partition such as projects/big, with the partitions nested below
	it.

# EXPRESSIONS

*--select*, *--group-by*, *--having* and *--sort* take expressions from a
small fixed grammar, not SQL. Lists are separated by commas or spaces; quote
any expression with parentheses from the shell.

Columns
	path, size, uid, gid, mode, atime, mtime, ctime.

Keys
	*user*, *group*: the owner and group by name; grouping is by number, and
	an id the user database cannot name prints as a number, often an account
	that no longer exists.

	*ext*: the lowercased extension. A compression suffix (gz, bgz, bz2, xz,
	zst, lz4, z) keeps the short extension before it, so reads.fastq.gz is
	fastq.gz. A name with no dot, a dotfile, and a suffix that does not look
	like a type count as (none).

	*dir*: the directory holding the file. *dir(*_N_*)*: its first _N_
	components below the crawl root, or . for a file in the root itself;
	takes a local index.

	*partition*: the index partition holding the file. *top*: that
	partition's top-level directory.

	*year(*_T_*)*, *month(*_T_*)*: the calendar year, or YYYY-MM, of a time.

	*age(*_T_*)*: the age of a time in whole days. *age(*_T_*,*_D1_*,*_D2_*,...)*:
	age buckets with these edges in days, labelled <30d, 30-90d, >=90d, and
	sorted in age order.

	*sizeclass*: a size bucket, each four times the last: <1K, 1K-4K, 4K-16K,
	up to >=1T, sorted in size order.

	*oct(mode)*: the permission bits as octal text, such as 0644.

Aggregates
	*count()*: files. *sum(*_X_*)*, *min(*_X_*)*, *max(*_X_*)*: total,
	smallest and largest. *mean(*_X_*)* (also *avg*), *median(*_X_*)*,
	*p(*_X_*,*_Q_*)* for the _Q_-th percentile, and *stddev(*_X_*)*.
	*distinct(*_X_*)*: the number of distinct values, of any key.
	*share(*_X_*)*: the group's sum(_X_) as a fraction of the sum over every
	matching file.

	_X_ is a number: size, uid, gid, mode, a time, age(_T_) or year(_T_). An
	aggregate of sizes prints as a size, and one of times as a time.
	median and p are exact: DuckDB holds each group's values, about 8 bytes a
	file, spilling to disk past its memory limit. *--approx* estimates them
	in fixed memory instead.

# OPTIONS

*-i*, *--index* _DIR_
	Path to the Parquet index directory, or s3://_BUCKET_/_PREFIX_ for an index
	built into an S3 bucket, read as *xdu-find*(1) reads one. Required. See
	also *XDU_INDEX* in _ENVIRONMENT_.

*-g*, *--group-by* _KEYS_
	Group by these keys.

*-s*, *--select* _COLUMNS_
	The columns to print, in order. Each column's header is its expression.

*--having* '_EXPR_ _FILTER_'
	Keep only the groups whose aggregate passes the filter. Repeatable. For
	example: 'sum(size) ge:1T' or 'max(mtime) older:2y'. Needs grouping or an
	aggregate; share() cannot be compared.

*--sort* _KEYS_
	Sort by these keys, each a key or aggregate when grouped; a leading -
	sorts descending, as in --sort=-sum(size). Ties fall to the group keys,
	or to the path for a listing, so a *--limit* always selects the same
	rows.

*-l*, *--limit* _N_
	Print at most _N_ rows; when grouped, _N_ groups.

*--total*
	With *--group-by*, add a last row, labelled (total), aggregating every
	matching file. *--limit* and *--having* leave it whole.

*--approx*
	Estimate median and p() with a t-digest, in fixed memory.

*-f*, *--format* table|csv|tsv|json
	Aligned columns with human-readable sizes and times (the default), CSV
	with a header row, the same tab-separated with tab, newline and backslash
	escaped, or one JSON array of objects. All but table carry raw values:
	bytes, epoch seconds, and shares as fractions. A table sizes its columns
	from its first 1000 rows.

*-h*, *--help*
	Print help information.

*-V*, *--version*
	Print version information.

# EXIT STATUS

0 when the query ran, whether or not any file matched; 1 when it failed; 2
for an argument it cannot parse, before the index is read.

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

Usage per owner in group 777, of files over 10 GiB:

	xdu-query -i /index/project --gid 777 --size gt:10G -g uid -s 'uid,sum(size)'

Owners of a terabyte or more of data untouched for two years:

	xdu-query -i /index/project --mtime older:2y -g user --having 'sum(size) ge:1T'

Size distribution per extension, the 20 largest:

	xdu-query -i /index/project -g ext -s 'ext,count(),sum(size),median(size),p(size,90)' -l 20

Bytes by year of last change in one project, oldest first:

	xdu-query -i /index/project -u gerstein -g 'year(mtime)' --sort 'year(mtime)'

World-writable files:

	xdu-query -i /index/project --mode /002 -s 'path,user,oct(mode),size'

Directories two levels down, with each one's newest file, and each one's
share of the whole:

	xdu-query -i /index/project -g 'dir(2)' -s 'dir(2),sum(size),share(size),max(mtime)' -l 50 --total

# SEE ALSO

*xdu*(1), *xdu-find*(1), *xdu-report*(1), *xdu-inspect*(1), *xdu-du*(1), *xdu-view*(1)
