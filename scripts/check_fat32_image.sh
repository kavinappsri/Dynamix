#!/bin/zsh
# Checks and repairs an unpartitioned FAT32 image on macOS, so that Dynamix will
# mount it writable again after it was not unmounted:
#   scripts/check_fat32_image.sh [image]

set -e

image="${1:-fat32.img}"
device=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount "$image" | awk 'NR==1 {print $1}')
{
  fsck_msdos -y "$device"
} always {
  hdiutil detach "$device" >/dev/null
}
# fsck_msdos may leave the in-use mark in the boot sector (byte 65). Only
# reached if the check succeeded.
printf '\0' | dd of="$image" bs=1 seek=65 conv=notrunc 2>/dev/null
echo "$image checked"
