#!/bin/zsh
# Makes a FAT32 disk image for testing, on macOS:
#   scripts/make_fat32_image.sh [image] [folder to copy onto it]
# then run with DYNAMIX_DISK=<image>, and in the shell: mount disk0 /mnt
# (lsblk shows the number the image was given.)

set -e

image="${1:-fat32.img}"
source_dir="$2"
if [[ -e "$image" ]]; then
  echo "$image exists; remove it first" >&2
  exit 1
fi

dd if=/dev/zero of="$image" bs=1m count=64 2>/dev/null
raw=(-imagekey diskimage-class=CRawDiskImage)

device=$(hdiutil attach $raw -nomount "$image" | awk 'NR==1 {print $1}')
newfs_msdos -F 32 -c 1 -v DYNAMIX "$device" >/dev/null
hdiutil detach "$device" >/dev/null

mountpoint=$(mktemp -d)
hdiutil attach $raw -mountpoint "$mountpoint" "$image" >/dev/null
if [[ -n "$source_dir" ]]; then
  cp -R "$source_dir"/. "$mountpoint"/
else
  print "Hello from FAT32" > "$mountpoint/hello.txt"
  mkdir "$mountpoint/A Folder"
  print "Long names work" > "$mountpoint/A Folder/a longer file name.txt"
fi
hdiutil detach "$mountpoint" >/dev/null
rmdir "$mountpoint"
echo "made $image"
