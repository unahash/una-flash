# Fixed controller-side operations of UNA Flash. All inputs are validated pins.
set -eu
umask 077
PATH=/bin:/sbin:/usr/bin:/usr/sbin:/opt/una/bin
export PATH
action=$1 mode=$2 mac=$3 boot=$4 kernel=$5 image=$6 partition=$7 recovery=$8 release=$9
shift 9
stage=$1
fail() { echo "$*" >&2; exit 1; }
[ "$(cat /proc/sys/kernel/random/boot_id)" = "$boot" ] || fail 'Controller rebooted'
[ "$(cat /sys/class/net/eth0/address)" = "$mac" ] || fail 'Controller MAC changed'
case "$mode" in
    stock) root=/dev; grep -Eq ' /dev (devtmpfs|tmpfs) rw[, ]' /proc/mounts || fail 'Expected RAM staging on /dev' ;;
    runtime|recovery) root=/run; grep -Eq ' /run tmpfs rw[, ]' /proc/mounts || fail 'Expected controller RAM on /run' ;;
    *) fail 'Unknown controller mode' ;;
esac
use_helper=0
mtd_helper=$stage/una-mtd-helper
if [ "$mode" != recovery ] && [ -x "$mtd_helper" ]; then
    use_helper=1
fi
# Only these top-level legacy third-party firmware config files are retired. All other config belongs to its owner.
legacy_files='.legacy_firmware_version legacy_firmware_cloud.conf legacy_firmware_pools.json'
legacy_config() (
    operation=$1
    shift
    cfg=/config
    if grep -q ' /config ' /proc/mounts; then
        [ ! -L "$cfg" ] && grep -Eq '^/dev/mtdblock2 /config jffs2 rw[, ]' /proc/mounts || {
            if [ "$operation" = snapshot ]; then
                for name in $legacy_files; do printf '%s -\n' "$name"; done
            fi
            return 0
        }
    else
        if [ "$mode" != recovery ]; then
            if [ "$operation" = snapshot ]; then
                for name in $legacy_files; do printf '%s -\n' "$name"; done
            fi
            return 0
        fi
        [ "$mode" = recovery ] && ! grep -Eq '^/dev/mtdblock2 ' /proc/mounts ||
            fail 'Configuration partition is not available'
        cfg=$root/una-flash-config-$$
        mkdir -m 700 "$cfg" || exit 1
        access=ro
        if [ "$operation" = remove ]; then access=rw; fi
        mount -t jffs2 -o "$access,nosuid,nodev,noexec" /dev/mtdblock2 "$cfg" || { rmdir "$cfg"; exit 1; }
        trap 'umount "$cfg" && rmdir "$cfg" || exit 1' EXIT
    fi
    [ -d "$cfg" ] && [ ! -L "$cfg" ] || fail 'Invalid configuration directory'
    if [ "$operation" = remove ]; then
        [ "$#" = 3 ] || fail 'Missing backup fingerprints'
    fi
    check_file() {
        file=$cfg/$1
        [ ! -L "$file" ] || fail "Unexpected symbolic link: $1"
        if [ ! -e "$file" ]; then size=-; return; fi
        [ -f "$file" ] && [ "$(stat -c %h "$file")" = 1 ] || fail "Unexpected file type: $1"
        size=$(stat -c %s "$file") && [ "$size" -le 1048576 ] || fail "Excessive backup size: $1"
    }
    matches_backup() {
        if [ "$size" = - ]; then [ "$2" = - ]; else [ "$(hash_file "$file")" = "$2" ]; fi ||
            fail "Configuration changed since backup: $1"
    }
    for name in $legacy_files; do
        check_file "$name"
        if [ "$operation" = snapshot ]; then
            printf '%s %s\n' "$name" "$size"
            if [ "$size" != - ]; then cat "$file" || exit 1; fi
        else
            matches_backup "$name" "$1"
            shift
        fi
    done
    if [ "$operation" = remove ]; then
        set -- "$legacy_version" "$legacy_cloud" "$legacy_pools"
        for name in $legacy_files; do
            check_file "$name"
            matches_backup "$name" "$1"
            if [ "$size" != - ]; then rm "$file" || exit 1; fi
            shift
        done
        sync || exit 1
        for name in $legacy_files; do
            [ ! -e "$cfg/$name" ] && [ ! -L "$cfg/$name" ] || fail "Removal failed: $name"
        done
    fi
)
if [ "$action" = snapshot ]; then
    legacy_config snapshot
    exit $?
fi
state=$root/una-flash-$boot
if [ "$action" = check ]; then
    [ ! -e "$state" ] || fail 'A transaction exists for this boot. Use UNA Flash Status.'
    work=$root/una-flash-inspect-$$
    mkdir -m 700 "$work" || fail 'Cannot claim temporary check directory'
else
    [ "$action" = install ] && [ "$(cat "$state/release")" = "$release" ] || fail 'Missing installation claim'
    work=$stage
fi
card=$work/card
mounted=0
on_error=preflight_failed
set_status() {
    echo "$1" > "$state/status.new" && mv "$state/status.new" "$state/status"
}
finish() {
    rc=$?
    trap - EXIT
    if [ "$rc" != 0 ] && [ "$action" = install ]; then set_status "$on_error"; fi
    if [ "$mounted" = 1 ]; then umount "$card" || exit 1; fi
    # Keep a staged backup available for service if automatic rollback failed.
    if [ "$on_error" != restore_failed ]; then
        rm -f "$work/candidate.img" "$work/backup.img" "$work/job.sh" "$work/dump-ok" "$work/una-mtd-helper"
        if [ -d "$card" ]; then rmdir "$card"; fi
        rmdir "$work"
    fi
    exit "$rc"
}
trap finish EXIT

runtime_mtd_dir=/usr/sbin
tool() {
    program=$1
    shift
    if [ "$mode" = recovery ]; then
        if [ ! -x "/opt/una/nand/$program" ]; then
            if [ "$program" = openssl ]; then
                OPENSSL_CONF=/dev/null /usr/bin/openssl "$@"
            else
                "/usr/sbin/$program" "$@"
            fi
        else
            OPENSSL_CONF=/dev/null /opt/una/nand/lib/ld-linux-armhf.so.3 --library-path /opt/una/nand/lib "/opt/una/nand/$program" "$@"
        fi
    elif [ "$mode" = runtime ]; then
        if [ "$program" = openssl ]; then
            OPENSSL_CONF=/dev/null /usr/bin/openssl "$@"
        elif [ "$runtime_mtd_dir" = /opt/una/nand ] && [ -x /opt/una/nand/lib/ld-linux-armhf.so.3 ]; then
            OPENSSL_CONF=/dev/null /opt/una/nand/lib/ld-linux-armhf.so.3 --library-path /opt/una/nand/lib "/opt/una/nand/$program" "$@"
        else
            "$runtime_mtd_dir/$program" "$@"
        fi
    elif [ "$program" = openssl ]; then
        OPENSSL_CONF=/dev/null /usr/bin/openssl "$@"
    else
        "/usr/sbin/$program" "$@"
    fi
}
hash_stream() {
    if [ "$mode" = recovery ] && [ -x /opt/una/nand/openssl ] && [ -x /opt/una/nand/lib/ld-linux-armhf.so.3 ]; then
        output=$(tool openssl dgst -sha256) || return 1
        printf '%s\n' "${output##* }"
    elif [ -x /usr/bin/openssl ]; then
        output=$(OPENSSL_CONF=/dev/null /usr/bin/openssl dgst -sha256) || return 1
        printf '%s\n' "${output##* }"
    elif command -v sha256sum >/dev/null 2>&1; then
        output=$(sha256sum) || return 1
        printf '%s\n' "${output%% *}"
    elif [ -x /opt/una/service-tools/debian/busybox ]; then
        output=$(/opt/una/service-tools/debian/busybox sha256sum) || return 1
        printf '%s\n' "${output%% *}"
    else
        return 1
    fi
}
hash_file() {
    if [ "$use_helper" = 1 ]; then
        "$mtd_helper" sha256 "$1"
    else
        hash_stream < "$1"
    fi
}
verify() {
    [ "$(hash_file "$1")" = "$2" ] || fail "Digest mismatch: $1"
}
read_partition() {
    name=$1 length=$2
    if [ "$use_helper" = 1 ]; then
        hash=$("$mtd_helper" sha256 "/dev/$name" "$length") || return 1
        [ "$(cat "/sys/class/mtd/$name/bad_blocks")" = 0 ] &&
            [ "$(cat "/sys/class/mtd/$name/ecc_failures")" = 0 ] || return 1
        printf '%s\n' "$hash"
        return 0
    fi
    rm -f "$work/dump-ok" || return 1
    hash=$(
        { if tool nanddump -q --omitoob --bb=skipbad -s 0 -l "$length" "/dev/$name"; then
              echo ok > "$work/dump-ok"
          fi
        } | hash_stream
    ) || return 1
    [ -s "$work/dump-ok" ] && [ "$(cat "/sys/class/mtd/$name/bad_blocks")" = 0 ] &&
        [ "$(cat "/sys/class/mtd/$name/ecc_failures")" = 0 ] || return 1
    printf '%s\n' "$hash"
}
find_pids() {
    if command -v pidof >/dev/null 2>&1; then
        pidof "$@" 2>/dev/null || :
    elif [ -x /bin/pidof ] || [ -x /usr/bin/pidof ] || [ -x /sbin/pidof ]; then
        pidof "$@" 2>/dev/null || :
    fi
}
stop_processes() {
    if command -v killall >/dev/null 2>&1; then
        killall "$@" >/dev/null 2>&1 || :
    else
        pids=$(find_pids "$@")
        if [ -n "$pids" ]; then
            kill $pids >/dev/null 2>&1 || :
        fi
    fi
}
idle() {
    # BusyBox pidof takes multiple names. An unavailable applet must fail closed.
    [ -x /bin/pidof ] || [ -x /usr/bin/pidof ] || [ -x /sbin/pidof ] || fail 'Cannot check for active miners'
    busy=$(pidof cgminer bmminer direct-miner z15e-miner || :)
    [ -z "$busy" ] && [ ! -e /tmp/z15-cgminer-control.lock ] || fail 'Miner or ownership lock active'
}
stop_stock_miner() {
    busy=$(find_pids cgminer bmminer direct-miner z15e-miner)
    [ -z "$busy" ] && return 0
    set_status stopping_miner
    if [ -x /etc/init.d/cgminer.sh ]; then /etc/init.d/cgminer.sh stop >/dev/null 2>&1 || :; fi
    if [ -x /etc/init.d/bmminer.sh ]; then /etc/init.d/bmminer.sh stop >/dev/null 2>&1 || :; fi
    sleep 1
    busy=$(find_pids cgminer bmminer direct-miner z15e-miner)
    if [ -n "$busy" ]; then
        stop_processes cgminer bmminer
        tries=0
        while [ "$tries" -lt 5 ]; do
            busy=$(find_pids cgminer bmminer direct-miner z15e-miner)
            [ -z "$busy" ] && break
            sleep 1
            tries=$((tries + 1))
        done
    fi
    if [ "$use_helper" = 1 ]; then
        busy=$(find_pids cgminer bmminer direct-miner z15e-miner)
        [ -z "$busy" ] && [ ! -e /tmp/z15-cgminer-control.lock ] || fail 'Miner or ownership lock active'
    else
        idle
    fi
}
stop_runtime_miner() {
    busy=$(find_pids una-firmware-v2 una-board-z15e z15e-miner cgminer bmminer direct-miner)
    [ -z "$busy" ] && return 0
    set_status stopping_miner
    stop_processes una-firmware-v2 una-board-z15e z15e-miner cgminer bmminer direct-miner
    tries=0
    while [ "$tries" -lt 5 ]; do
        busy=$(find_pids una-firmware-v2 una-board-z15e z15e-miner cgminer bmminer direct-miner)
        [ -z "$busy" ] && break
        sleep 1
        tries=$((tries + 1))
    done
    [ -z "$(find_pids una-firmware-v2 una-board-z15e z15e-miner cgminer bmminer direct-miner)" ] ||
        fail 'Could not stop active UNA OS runtime service before NAND write'
}

if [ "$action" = install ]; then set_status preflight; fi
[ "$(uname -m)" = armv7l ] || fail 'Expected a Zynq ARMv7 controller'
grep -qw root=/dev/ram /proc/cmdline || fail 'Expected a RAM root filesystem'
[ -r /proc/mounts ] && ! grep -Eq '^/dev/(mtd1|mtdblock1)[[:space:]]' /proc/mounts || fail 'Active NAND rootfs'
for slot in mtd0 mtd1 mtd4; do
    grep -q "^${slot}:" /proc/mtd || fail "Missing NAND partition $slot in /proc/mtd"
done
if [ "$use_helper" = 1 ]; then
    "$mtd_helper" check-geometry >/dev/null || fail 'Unqualified or unhealthy NAND geometry'
else
    for slot in mtd0 mtd1 mtd4; do
        [ -c "/dev/$slot" ] && [ "$(cat "/sys/class/mtd/$slot/writesize")" = 2048 ] &&
            [ "$(cat "/sys/class/mtd/$slot/erasesize")" = 131072 ] || fail 'Unqualified NAND geometry'
    done
    for slot in mtd0 mtd1 mtd4; do
        [ "$(cat "/sys/class/mtd/$slot/bad_blocks")" = 0 ] &&
            [ "$(cat "/sys/class/mtd/$slot/ecc_failures")" = 0 ] || fail "Unhealthy NAND on $slot"
    done
fi
if [ "$mode" = stock ]; then
    [ ! -e /etc/una/boot-mode ] || fail 'Controller reports UNA boot-mode; reconnect to detect mode'
    if [ "$use_helper" = 0 ]; then
        for binary in /usr/sbin/nanddump /usr/sbin/flash_erase /usr/sbin/nandwrite; do
            [ -x "$binary" ] || fail "Missing stock tool: $binary"
        done
        if [ ! -x /usr/bin/openssl ] && ! command -v sha256sum >/dev/null 2>&1; then
            fail 'Missing SHA-256 tool (sha256sum or /usr/bin/openssl)'
        fi
        [ -x /bin/pidof ] || [ -x /usr/bin/pidof ] || [ -x /sbin/pidof ] || fail 'Cannot check for active miners'
    fi
    busy=$(find_pids cgminer bmminer direct-miner z15e-miner)
    if [ "$action" = check ] && [ -n "$busy" ]; then
        echo "Warning: stock miner is running ($busy) and will be stopped before NAND write" >&2
    fi
elif [ "$mode" = runtime ]; then
    [ "$(cat /etc/una/boot-mode)" = runtime ] || fail 'Expected installed UNA OS runtime'
    if [ "$use_helper" = 0 ]; then
        if [ -x /usr/sbin/nanddump ] && [ -x /usr/sbin/flash_erase ] && [ -x /usr/sbin/nandwrite ]; then
            runtime_mtd_dir=/usr/sbin
        elif [ -x /opt/una/nand/nanddump ] && [ -x /opt/una/nand/flash_erase ] && [ -x /opt/una/nand/nandwrite ]; then
            runtime_mtd_dir=/opt/una/nand
        else
            fail 'NAND tools are not available in this clean UNA OS runtime. Update via the UNA OS web UI OTA or boot from a recovery SD card.'
        fi
        if [ ! -x /usr/bin/openssl ] && ! command -v sha256sum >/dev/null 2>&1 && [ ! -x /opt/una/service-tools/debian/busybox ]; then
            fail 'Missing SHA-256 tool in UNA OS runtime'
        fi
        [ -x /bin/pidof ] || [ -x /usr/bin/pidof ] || [ -x /sbin/pidof ] || fail 'Cannot check for active miners'
    fi
    busy=$(find_pids una-firmware-v2 una-board-z15e z15e-miner cgminer bmminer direct-miner)
    if [ "$action" = check ] && [ -n "$busy" ]; then
        echo "Warning: UNA OS service is running ($busy) and will be stopped before NAND write" >&2
    fi
else
    [ "$(cat /etc/una/boot-mode)" = installer ] && grep -qw una_clean_installer=1 /proc/cmdline || fail 'Boot the matching manual recovery SD'
    [ -x /opt/una/bin/una-nand ] && [ -b /dev/mmcblk0p1 ] || fail 'Manual recovery installer or SD is missing'
    mkdir "$card"
    mount -t vfat -o ro,nosuid,nodev,noexec /dev/mmcblk0p1 "$card"
    mounted=1
    [ ! -e "$card/UNA-NAND-STATUS.txt" ] || fail 'SD contains a previous installation status; inspect it first'
    verify "$card/uramdisk.image.gz" "$recovery"
    verify "$card/bin/uramdisk.image.gz" "$image"
    verify "$card/bin/uImage" "$kernel"
    needs_backup=1
    if [ -e "$card/UNA-NAND-BACKUP" ]; then
        if [ -f "$card/UNA-NAND-BACKUP/mac.txt" ]; then
            [ "$(cat "$card/UNA-NAND-BACKUP/mac.txt")" = "$mac" ] || fail 'SD backup belongs to another device'
        fi
        needs_backup=0
    fi
    umount "$card"
    mounted=0
fi
actual=$(read_partition mtd1 33554432) || fail 'Primary ramdisk readback failed'
nand_action=program
if [ "$actual" = "$partition" ]; then
    nand_action=reuse
fi
if [ "$action" = check ]; then echo "$nand_action"; exit 0; fi
[ "$#" = 4 ] || fail 'Missing external backup fingerprints'
legacy_version=$2 legacy_cloud=$3 legacy_pools=$4

if [ "$nand_action" = reuse ]; then
    : # Full verified readback already matches the selected image.
elif [ "$mode" = recovery ]; then
    if [ "$needs_backup" = 1 ]; then
        set_status backing_up
        /opt/una/bin/una-nand backup
    fi
    idle
    set_status installing
    on_error=install_failed
    /opt/una/bin/una-nand install
    [ "$(read_partition mtd1 33554432)" = "$partition" ] || fail 'Final ramdisk readback failed'
else
    verify "$work/candidate.img" "$image"
    if [ "$mode" = stock ]; then
        stop_stock_miner
    else
        stop_runtime_miner
    fi
    set_status backing_up
    if [ "$use_helper" = 1 ]; then
        backup_hash=$("$mtd_helper" dump /dev/mtd1 33554432 "$work/backup.img") ||
            fail 'Failed to back up current mtd1'
        set_status installing
        on_error=restore_failed
        flash_rc=0
        "$mtd_helper" flash /dev/mtd1 "$work/candidate.img" "$image" "$partition" "$work/backup.img" || flash_rc=$?
        if [ "$flash_rc" != 0 ]; then
            if [ "$flash_rc" = 10 ]; then
                on_error=restored
            elif [ "$flash_rc" = 1 ]; then
                on_error=preflight_failed
            fi
            exit 1
        fi
    else
        tool nanddump -q --omitoob --bb=skipbad -s 0 -l 33554432 /dev/mtd1 > "$work/backup.img" ||
            fail 'Failed to back up current mtd1'
        [ "$(cat /sys/class/mtd/mtd1/bad_blocks)" = 0 ] &&
            [ "$(cat /sys/class/mtd/mtd1/ecc_failures)" = 0 ] || fail 'Unhealthy NAND during mtd1 backup'
        backup_hash=$(hash_stream < "$work/backup.img") || fail 'Failed to hash mtd1 backup'
        program_public() {
            tool flash_erase /dev/mtd1 0 0 && tool nandwrite -p -s 0 /dev/mtd1 "$1" && sync &&
                [ "$(read_partition mtd1 33554432)" = "$2" ]
        }
        set_status installing
        on_error=restore_failed
        if ! program_public "$work/candidate.img" "$partition"; then
            set_status restoring || :
            if [ "$(hash_stream < "$work/backup.img")" = "$backup_hash" ] &&
               program_public "$work/backup.img" "$backup_hash"; then on_error=restored; fi
            exit 1
        fi
    fi
fi
on_error=cleanup_failed
echo "$nand_action" > "$state/nand"
if [ "$mode" = runtime ] && [ -e /config/una/board-support/expected-boot.json ]; then
    rm -f /config/una/board-support/expected-boot.json || :
    sync || :
fi
set_status cleaning_legacy_firmware
legacy_config remove "$legacy_version" "$legacy_cloud" "$legacy_pools"
set_status verified
