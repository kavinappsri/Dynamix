#!/bin/zsh
# shellcheck disable=all

set -e

kernel="$1"
if [[ -z "$kernel" || ! -f "$kernel" ]]; then
  kernel=$(ls -t target/x86_64-unknown-none/{release,debug}/dynamix_kernel(N) | head -n 1)
fi
if [[ -z "$kernel" || ! -f "$kernel" ]]; then
  echo "run_x64.sh: no x86_64 kernel found; build it first (cargo build --target x86_64-unknown-none -p kernel)" >&2
  exit 1
fi

profile=${kernel:A:h:t}
target_dir=${kernel:A:h:h:h}

loader_args=(--target x86_64-unknown-uefi -p loader)
case "$profile" in
  debug)   ;;
  release) loader_args+=(--release) ;;
  *)       loader_args+=(--profile "$profile") ;;
esac

cargo build "${loader_args[@]}"

mkdir -p esp/EFI/BOOT
cp "$target_dir/x86_64-unknown-uefi/$profile/dynamix_loader.efi" esp/EFI/BOOT/BOOTX64.EFI
cp "$kernel" esp/EFI/BOOT/dynamix_kernel.elf

# DYNAMIX_DISK=<image> attaches it as a disk; DYNAMIX_DISK_TYPE picks the kind:
# virtio (the default), ahci or nvme.
DYNAMIX_DISK="fat32.img"
DISK_ARGS=()
if [[ -n "$DYNAMIX_DISK" ]]; then
  DISK_ARGS=(-drive "file=$DYNAMIX_DISK,format=raw,if=none,id=disk0")
  case "${DYNAMIX_DISK_TYPE:-virtio}" in
    virtio) DISK_ARGS+=(-device virtio-blk-pci,drive=disk0) ;;
    # q35 has an AHCI adapter built in; the boot disk is on its first port.
    ahci)   DISK_ARGS+=(-device ide-hd,drive=disk0,bus=ide.2) ;;
    nvme)   DISK_ARGS+=(-device nvme,drive=disk0,serial=dynamix0) ;;
    *)      echo "unknown DYNAMIX_DISK_TYPE: $DYNAMIX_DISK_TYPE" >&2; exit 1 ;;
  esac
fi

qemu-system-x86_64 \
  -machine q35,smm=off \
  -cpu qemu64 \
  -smp "${DYNAMIX_CPUS:-4}" \
  -m 256M \
  -drive if=pflash,format=raw,readonly=on,file=ovmf/OVMF_CODE.fd \
  -drive if=pflash,format=raw,file=ovmf/OVMF_VARS.fd \
  -drive format=raw,file=fat:rw:esp \
  "${DISK_ARGS[@]}" \
  -monitor none\
  -serial stdio \
  -net none \
  -d "${QEMU_DEBUG:-int,cpu_reset,guest_errors}" \
  -no-reboot \
  -acpitable file=scripts/spcr.aml\
  -D dynamix64.log