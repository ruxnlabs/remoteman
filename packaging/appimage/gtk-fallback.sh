# Sourced by both AppRuns, with $here set to the AppImage's folder and $packed to the folder of
# fallback libraries (the viewer's usr/lib/gtk, the host's usr/lib/fallback).
#
# GTK 4 and libadwaita travel in usr/lib/gtk with the libraries they need, built on Ubuntu
# 25.10 (GTK 4.20, libadwaita 1.8). The computer's own copy of each library is used wherever
# it has one: it matches the computer's theme and its other GTK programs, and a rolling
# distribution's is newer. Only the ones it lacks (libadwaita on a KDE desktop, say, or all of
# GTK on a computer without it) are taken from here: each is linked into a folder of its own
# for this run, and that folder goes first in LD_LIBRARY_PATH. Nothing else is in that folder,
# so nothing the computer has is replaced.
gtk_fallback() {
    packed="${packed:-$here/usr/lib/gtk}"
    [ -d "$packed" ] || return 0
    ldconfig=$(command -v ldconfig || for l in /sbin/ldconfig /usr/sbin/ldconfig /usr/bin/ldconfig; do [ -x "$l" ] && echo "$l" && break; done)
    # What the computer has: "libfoo.so.1 (libc6,x86-64...) => /usr/lib/libfoo.so.1". Without
    # ldconfig nothing can be told apart, and everything packed is used.
    have=$("$ldconfig" -p 2>/dev/null | awk '/x86-64/ { print $1 }')
    runtime="${XDG_RUNTIME_DIR:-/tmp}"
    [ -d "$runtime" ] && [ -w "$runtime" ] || runtime=/tmp
    # One folder per mounted AppImage: two open at once each keep their own. The folders of
    # AppImages no longer mounted are cleared away.
    for old in "$runtime"/remoteman-libs-*; do
        [ -d "$old" ] || continue
        [ -d "/tmp/${old##*/remoteman-libs-}" ] || [ "$old" = "$runtime/remoteman-libs-${here##*/}" ] || rm -rf "$old"
    done
    fill="$runtime/remoteman-libs-${here##*/}"
    rm -rf "$fill"
    mkdir -p "$fill" || return 0
    for lib in "$packed"/*.so*; do
        name=${lib##*/}
        printf '%s\n' "$have" | grep -qxF "$name" || ln -s "$lib" "$fill/$name"
    done
    # The computer has all of them.
    if [ -z "$(ls -A "$fill")" ]; then
        rmdir "$fill"
        return 0
    fi
    # GTK's own settings (the file chooser's, say) are looked up by name and stop the program
    # if missing: where GTK itself is taken from here, its schemas are too.
    if [ -e "$fill/libgtk-4.so.1" ]; then
        export GSETTINGS_SCHEMA_DIR="$here/usr/share/remoteman/gtk-schemas${GSETTINGS_SCHEMA_DIR:+:$GSETTINGS_SCHEMA_DIR}"
    fi
    export LD_LIBRARY_PATH="$fill${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
}
gtk_fallback
