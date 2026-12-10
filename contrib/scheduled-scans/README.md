# Scheduled scans

Two scripts that rebuild a cluster's xdu indexes on a schedule from Slurm's `scrontab`, one job per
fileset. They are operator tooling, not part of the release tarball.

- `xdu-scan.sh CONF FILESET` indexes one fileset. A snapshot fileset is crawled from its newest
  snapshot into `INDEX_ROOT/<fileset>-<snapshot>`, and a snapshot whose index already carries
  `.xdu-complete` is skipped, so a nightly job costs nothing on a day with no new snapshot. A live
  fileset is crawled in place into `INDEX_ROOT/<fileset>-<timestamp>`. On success the script
  repoints `INDEX_ROOT/<fileset>-latest` at the new index by a rename, so readers can keep a fixed
  `-i` path and never see a half-written index.
- `make-scrontab.sh CONF` prints the scrontab for every fileset in `CONF`. Slurm reads only the
  scrontab, so the partition, core count, time limit and schedule live in the config and reach Slurm
  through this script; regenerate and reinstall after changing them.

Copy `example.conf` per cluster and keep the copies out of version control: they name a site's
storage layout and a root cron job.

## Setup

```sh
./make-scrontab.sh mycluster.conf > mycluster.scrontab
cp xdu-scan.sh mycluster.conf "$SCRIPT_DIR"/
mkdir -p "$INDEX_ROOT"/logs
# One trial run as root before scheduling:
sbatch -p "$PARTITION" -N 1 -n 1 -c "$CORES" -o "$INDEX_ROOT"/logs/%x-%j.out \
    "$SCRIPT_DIR"/xdu-scan.sh "$SCRIPT_DIR"/mycluster.conf home
scrontab -l                      # as root; installing a file replaces root's whole scrontab
scrontab mycluster.scrontab
```

## Choices the scripts make

The newest snapshot is chosen by name, not by directory mtime: a snapshot's root directory keeps the
live root's mtime, so many snapshots share one. That is why each snapshot fileset takes a pattern.
VAST, for one, keeps hourly and daily snapshots in one `.snapshot` directory under different
prefixes, and across prefixes the names do not sort by date.

Snapshots are listed with a shell glob rather than `find`. VAST reports each snapshot with the
inode of `.snapshot` itself, and `find` treats that as a filesystem loop and exits non-zero.

Every run passes `--mirror-permissions` and `--allow-errors`. Without the second, one unreadable
file on a live tree fails the whole night's run; with it, the marker records the error count, and
`xdu-inspect` reports it.

Old indexes are never removed. A live fileset gains a full index every run.

## Running as root

When the scripts or `XDU_BIN` sit on an NFS mount that maps root to an unprivileged user, root can
read them only if they are world-readable, and cannot write there: copy files into place as their
owner. The same mapping on a scanned filesystem would hide most of it from the crawl.
