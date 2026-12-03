# Invoked inside Bubblewrap's private mount namespace. The staging directory
# is tmpfs. Mount(2) requires an existing destination and never creates it.
set -eu
stage=$1
count=$2
shift 2
i=0
while [ "$i" -lt "$count" ]; do
    target=$1
    shift
    parent=${target%/*}
    if [ ! -e "$target" ]; then
        # Preserve an absent deployment entry. Existing siblings (including
        # the SQLite store and session directories) resolve to the real home.
        # All mountpoints and links created below belong to a private tmpfs.
        test -n "$parent"
        test -d "$parent"
        case "$stage/" in "$parent/"*) exit 1 ;; esac
        alias="$stage/parent-$i"
        shadow="$stage/shadow-$i"
        /bin/mkdir "$alias" "$shadow"
        /bin/mount -n --bind "$parent" "$alias"
        # Create private mountpoints for any snapshot files sharing this
        # directory, even when several deployment files disappeared together.
        remaining=$((count-i))
        for path in "$target" "$@"; do
            [ "$remaining" -gt 0 ] || break
            remaining=$((remaining-1))
            [ "${path%/*}" = "$parent" ] || continue
            case "$path" in /*) ;; *) continue ;; esac
            : > "$shadow/${path##*/}"
        done
        for entry in "$alias"/* "$alias"/.[!.]* "$alias"/..?*; do
            sibling="$shadow/${entry##*/}"
            [ ! -e "$sibling" ] || continue
            if [ -L "$entry" ]; then
                /bin/cp -P -- "$entry" "$sibling"
            elif [ -d "$entry" ]; then
                /bin/mkdir "$sibling"
                /bin/mount -n --rbind "$parent/${entry##*/}" "$sibling"
            elif [ -e "$entry" ]; then
                /bin/ln -s "$entry" "$sibling"
            fi
        done
        /bin/mount -n --rbind "$shadow" "$parent"
        /bin/mount -n -o remount,bind,ro "$parent"
    fi
    /bin/mount -n --bind "$stage/file-$i" "$target"
    /bin/mount -n -o remount,bind,ro "$target"
    i=$((i+1))
done
/bin/mount -n -o remount,ro "$stage"
exec /usr/bin/setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all --no-new-privs -- "$@"
