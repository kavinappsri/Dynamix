#!/bin/zsh

BINARY_PATH="$1"
BINARY_BIN="${BINARY_PATH}.bin"

rust-objcopy -O binary "$BINARY_PATH" "$BINARY_BIN"

DEBUG_ARGS=()
if [[ -n "$DYNAMIX_GDB" ]]; then
  GDB_PORT="${DYNAMIX_GDB_PORT:-1234}"
  DEBUG_ARGS=(-gdb "tcp:127.0.0.1:${GDB_PORT}" -S)
  echo ">>> QEMU is paused, waiting for a debugger on 127.0.0.1:${GDB_PORT}" >&2
fi

KEYBOARD_ARGS=(-device virtio-keyboard-device)
# The same keyboard behind PCI instead of virtio-mmio.
[[ "$DYNAMIX_VIRTIO" == pci ]] && KEYBOARD_ARGS=(-device virtio-keyboard-pci)
# Without a keyboard the shell reads the serial port.
[[ -n "$DYNAMIX_NO_KEYBOARD" ]] && KEYBOARD_ARGS=()

# DYNAMIX_DISK=<image> attaches it as a disk; DYNAMIX_DISK_TYPE picks the kind:
# virtio (the default), ahci or nvme.
DISK_ARGS=()
if [[ -n "$DYNAMIX_DISK" ]]; then
  DISK_ARGS=(-drive "file=$DYNAMIX_DISK,format=raw,if=none,id=disk0")
  BUS=device
  [[ "$DYNAMIX_VIRTIO" == pci ]] && BUS=pci
  case "${DYNAMIX_DISK_TYPE:-virtio}" in
    virtio) DISK_ARGS+=(-device "virtio-blk-$BUS,drive=disk0") ;;
    ahci)   DISK_ARGS+=(-device ahci,id=ahci0 -device ide-hd,drive=disk0,bus=ahci0.0) ;;
    nvme)   DISK_ARGS+=(-device nvme,drive=disk0,serial=dynamix0) ;;
    *)      echo "unknown DYNAMIX_DISK_TYPE: $DYNAMIX_DISK_TYPE" >&2; exit 1 ;;
  esac
fi

qemu-system-arm \
  "${DEBUG_ARGS[@]}" \
  -machine "virt,gic-version=${DYNAMIX_GIC:-2},virtualization=${DYNAMIX_EL2:-off},highmem=off" \
  -cpu "${DYNAMIX_CPU:-cortex-a7}" \
  -smp "${DYNAMIX_CPUS:-4}" \
  -device ramfb \
  "${KEYBOARD_ARGS[@]}" \
  "${DISK_ARGS[@]}" \
  -serial stdio \
  -monitor none \
  -d "${QEMU_DEBUG:-int,guest_errors}" \
  -D dynamix_asm_v7.log \
  -kernel "$BINARY_BIN"