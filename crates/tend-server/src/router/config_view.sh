# Invoked inside Bubblewrap's private mount namespace. The staging directory
# is tmpfs. Mount(2) requires an existing destination and never creates it.
set -eu
stage=$1
helper=$2
count=$3
shift 3
i=0
while [ "$i" -lt "$count" ]; do
    target=$1
    shift
    parent=${target%/*}
    if [ ! -e "$target" ]; then
        # Leave every unpinned name on the live backing directory, including
        # names created after recovery (SQLite databases, journals and renames).
        test -n "$parent"
        test -d "$parent"
        case "$stage/" in "$parent/"*) exit 1 ;; esac
        alias="$stage/parent-$i"
        pins="$stage/pins-$i"
        view="$stage/view-$i"
        /bin/mkdir "$alias" "$pins" "$view"
        /bin/mount -n --rbind "$parent" "$alias"
        remaining=$((count-i))
        for path in "$target" "$@"; do
            [ "$remaining" -gt 0 ] || break
            remaining=$((remaining-1))
            [ "${path%/*}" = "$parent" ] || continue
            : > "$pins/${path##*/}"
        done
        exec 3<>/dev/fuse
        /bin/mount -in -t fuse -o "fd=3,rootmode=40000,user_id=$(id -u),group_id=$(id -g),default_permissions,nosuid,nodev" tend-router-view "$view"
        /usr/bin/setpriv --pdeathsig KILL --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs -- "$helper" "$alias" "$pins" </dev/null >/dev/null &
        exec 3>&-
        /bin/mount -n --bind "$view" "$parent"
    fi
    /bin/mount -n --bind "$stage/file-$i" "$target"
    /bin/mount -n -o remount,bind,ro "$target"
    i=$((i+1))
done
/bin/mount -n -o remount,ro "$stage"
exec /usr/bin/setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs -- "$@"
