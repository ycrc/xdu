#!/bin/bash
# Index one fileset with xdu, as a cluster's config describes it. Run from root's
# scrontab, which make-scrontab.sh writes from the same config:
#
#   xdu-scan.sh CONF FILESET
#
# A snapshot fileset is indexed from its newest snapshot whose name matches the
# fileset's pattern, into $INDEX_ROOT/<fileset>-<snapshot>; a live one is indexed
# in place, into $INDEX_ROOT/<fileset>-<timestamp>. A snapshot whose index already
# carries a completion marker is not crawled again. On success <fileset>-latest
# is repointed at the new index, so readers can use a fixed path.
set -euo pipefail

usage='usage: xdu-scan.sh CONF FILESET'
conf=${1:?$usage}
fileset=${2:?$usage}
# shellcheck source=/dev/null
source "$conf"

: "${XDU_BIN:?XDU_BIN is not set in $conf}"
: "${INDEX_ROOT:?INDEX_ROOT is not set in $conf}"
JOBS=${SLURM_CPUS_PER_TASK:-${CORES:?CORES is not set in $conf}}
MIRROR=${MIRROR:-acl}

# Resolved once, so repointing a current link mid-run cannot swap the binary.
if [[ -x $XDU_BIN/xdu ]]; then
    XDU=$(readlink -f "$XDU_BIN/xdu")
elif [[ -x $XDU_BIN/bin/xdu ]]; then
    XDU=$(readlink -f "$XDU_BIN/bin/xdu")
else
    echo "xdu-scan: no xdu in $XDU_BIN or $XDU_BIN/bin" >&2
    exit 2
fi

kind=
for entry in "${FILESETS[@]}"; do
    read -r name k p pat <<<"$entry"
    if [[ $name == "$fileset" ]]; then
        kind=$k path=$p pattern=${pat:-*}
        break
    fi
done

case $kind in
snap)
    # A glob, not find: VAST gives each snapshot the inode of .snapshot itself,
    # and find reports that as a filesystem loop and exits non-zero. The pattern
    # is left unquoted so it globs. Newest by name, since the names within one
    # pattern carry a fixed-width timestamp; directory mtimes do not order them,
    # as a snapshot's root keeps the live root's mtime.
    shopt -s nullglob
    snaps=("$path"/$pattern/)
    shopt -u nullglob
    snap=$(printf '%s\n' "${snaps[@]%/}" | sed 's#.*/##' | sort -V | tail -n 1)
    if [[ -z $snap ]]; then
        echo "xdu-scan: no snapshot matching '$pattern' under $path" >&2
        exit 1
    fi
    src=$path/$snap
    outdir=$INDEX_ROOT/$fileset-$snap
    if [[ -e $outdir/.xdu-complete ]]; then
        echo "xdu-scan: $outdir is already complete; nothing to do"
        exit 0
    fi
    ;;
live)
    src=$path
    outdir=$INDEX_ROOT/$fileset-$(date +%Y%m%dT%H%M%S)
    ;;
'')
    echo "xdu-scan: no fileset '$fileset' in $conf" >&2
    exit 2
    ;;
*)
    echo "xdu-scan: fileset '$fileset' has kind '$kind'; expected snap or live" >&2
    exit 2
    ;;
esac

echo "xdu-scan: $src -> $outdir with $JOBS jobs ($XDU)"
"$XDU" "$src" -o "$outdir" -j "$JOBS" --mirror-permissions="$MIRROR" --allow-errors

# ln -sfn onto an existing link is not atomic; a rename over it is.
ln -sfn "$(basename "$outdir")" "$INDEX_ROOT/.$fileset-latest.tmp"
mv -T "$INDEX_ROOT/.$fileset-latest.tmp" "$INDEX_ROOT/$fileset-latest"
echo "xdu-scan: done; $INDEX_ROOT/$fileset-latest -> $(basename "$outdir")"
