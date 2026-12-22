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

qemu-system-aarch64 \
  "${DEBUG_ARGS[@]}" \
  -machine virt \
  -cpu cortex-a72 \
  -smp "${DYNAMIX_CPUS:-4}" \
  -device ramfb \
  -device virtio-keyboard-device \
  -serial stdio \
  -monitor none \
  -d "${QEMU_DEBUG:-int,guest_errors}" \
  -D dynamix_asm.log \
  -kernel "$BINARY_BIN"