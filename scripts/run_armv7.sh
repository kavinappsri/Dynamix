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

# DYNAMIX_DISK=<image> attaches it as a virtio block device.
DISK_ARGS=()
if [[ -n "$DYNAMIX_DISK" ]]; then
  BUS=device
  [[ "$DYNAMIX_VIRTIO" == pci ]] && BUS=pci
  DISK_ARGS=(-drive "file=$DYNAMIX_DISK,format=raw,if=none,id=disk0" -device "virtio-blk-$BUS,drive=disk0")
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