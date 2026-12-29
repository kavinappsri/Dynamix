# How Interrupts Work

This file explains how the interrupt system works, and how
you'd use it from a driver. If that's not what you're looking for, then you're probably in the wrong place

Keep in mind that this file may be outdated, So your best information source should be the source code.


## The things

There's are a few things you have to know to use interrupts, mainly
* Know which interrupt your device uses (an `Irq`)
* Write a handler (a closure)
* Register it, and turn it on

Let's start with the first one.

## Irq numbers

An `Irq` is just a number

```rust
use crate::device::class::interrupt_controller::Irq;

static IRQ = Irq(33);
```

What the number means depends on the machine. On ARM, it's the id the GIC gives the interrupt (0-15 are software
interrupts, 16-31 are per-core ones like the timer, 32 and up are normal devices). On x86_64 it's the GSI
(global system interrupt) number, which is whatever the I/O APIC pin the device is wired to is called.
You can get those numbers like so:

- FDT: the `interrupts` property of your device's node. For the GIC it's 3 numbers: type (0 = normal device,
  1 = per-core), the interrupt number, and some flags. The id the GIC uses is `number + 32` for type 0, and
  `number + 16` for type 1.
- x86_64 legacy (ISA) devices: use `interrupts::isa_irq(line)`. Firmware is allowed to rewire these (the PIT's
  IRQ0 usually ends up on GSI 2), so never assume line N is GSI N. It returns the `Irq` *and* how it's signaled
- PCI devices (any arch): you don't need the number. Call `dev.pci_request_irq(handler)` on the device; it uses
  MSI-X where the controller can take messages (x86_64), and the INTx line otherwise (ARM). x86_64 has no INTx
  support yet, so a device without MSI-X there has to be polled.

## The handler

A handler is a closure (or a function) that takes the `Irq` that fired and returns whether the interrupt was yours.
It is `Fn(Irq) -> IrqStatus + Send + Sync + 'static`, so it owns, or borrows for `'static`, whatever it needs. In a
driver that is usually a `&'static` reference to the driver itself.

```rust
use crate::runtime::interrupts::{Irq, IrqStatus};

fn my_uart_handler(uart: &MySerialDriver) -> IrqStatus {
    if !uart.has_pending_byte() {
        return IrqStatus::NotMine;
    }
    let byte = uart.read_byte();
    // ... put it somewhere ...
    IrqStatus::Handled
}

fn somewhere() {
    let handler = move |_irq: Irq| my_uart_handler(uart);
}
```

The handler may run on any core, even at the same time as itself, which is why it has to be `Sync`: anything it
changes belongs in an atomic or a lock. It is dropped when you `unregister` it.

`IrqStatus::NotMine` is for shared lines. If you're the only device on your line, just always return `IrqStatus::Handled`.

A few general rules of thumb to keep in mind when writing a handler,

- Try to be quick. Read the data, clear the interrupt, get out.
- Don't block or wait on anything.
- Don't allocate. The heap _is_ interrupt safe, but allocating in a handler is probably not a great idea. (Registering
  a handler allocates, once; calling it never does.)
- Only take `IrqSpinLock`s (more on that below).
- Don't call `unregister` from a handler on its own line, it'll wait for itself forever.

## Registering

The easy way is `request_irq` (or `request`, which takes a device and the index of its interrupt instead). It sets how the line is signaled, registers your handler, and turns the line on

```rust
use crate::runtime::interrupts::{self, Irq, Polarity, Trigger, IrqError};

pub fn my_random_fn_so_that_i_dont_get_bombed_by_syntax_errors() -> Result<(),IrqError> {
    let handle = interrupts::request_irq(irq, Trigger::Level, Polarity::ActiveHigh, handler)?;
}
```

`Trigger` and `Polarity` describe how your device signals. Look at your device's docs (or the FDT flags / ACPI
tables). Level-triggered means the line stays asserted until you clear it in the device, edge-triggered means it gives
a single pulse.

A few things to know

- The GIC can only do active-high lines, `configure` returns `IrqError::Unsupported` for active-low on ARM.
- Software interrupts (see below) can't be configured. Use `register` and `enable` for those instead of `request_irq`.
- `request_irq` returns an `IrqHandle`. You might want to hold on to that if you're ever going to need to unregister your
  handler

If you need more control, `request_irq` is just these three calls in a row

```rust
pub fn my_random_fn_so_that_i_dont_get_bombed_by_syntax_errors() -> Result<(),IrqError> {
    interrupts::configure(irq, Trigger::Level, Polarity::ActiveHigh)?;
    let handle = interrupts::register(irq, handler)?;
    interrupts::enable(irq)?;
}
```

`register` alone doesn't turn the line on, so you can set everything up and only enable it when you're ready.
`disable(irq)` masks it again.

To remove a handler

```rust
pub fn my_random_fn_so_that_i_dont_get_bombed_by_syntax_errors() -> Result<(),IrqError> {
    interrupts::unregister(handle)?;
}
```

When that returns, your handler isn't running on any core, will never be called again, and has been dropped.

## Locking

A normal `SpinLock` doesn't turn interrupts off. If the code you interrupted was holding a lock,
and your handler tries to take the same lock, this will deadlock (groundbreaking, right?).

So there's 2 locks

- `SpinLock`: doesn't touch interrupts.
- `IrqSpinLock`: turns interrupts off on this core while it's held, and puts them back the way they were after.

The PMM, the heap and the MMU all use `IrqSpinLock` already, which is why you can safely allocate frames with
interrupts on. If you just need interrupts off for a moment without a lock

```rust
use crate::arch::cpu;

pub fn my_random_fn_so_that_i_dont_get_bombed_by_syntax_errors() {
    let state = cpu::irq_save();   // turns them off, remembers what they were
    // ... critical section ...
    cpu::irq_restore(state); // puts them back the way they were
} 
```

Using `irq_save`/`irq_restore` instead of `irq_disable`/`irq_enable` means it still works if it's nested inside
another critical section.

## Turning it all on

A controller driver registers itself with the controller class when it binds. After the drivers have bound, the
driver core calls `interrupts::install(controller)` once with the first controller, which sets it up on the boot
core. You don't call it from a driver, so you're probably never going to have to worry about it. Other cores call
`interrupts::init_this_cpu()` themselves when they start.

## Software interrupts

Every controller can also trigger an interrupt on purpose, on the core that asks for it (SGIs on the GIC, a
self-IPI on x86_64).

```rust
pub fn my_random_fn_so_that_i_dont_get_bombed_by_syntax_errors() -> Result<(),IrqError> {
    let irq = interrupts::software_irq(0).expect("no software interrupts");
    let handle = interrupts::register(irq, my_handler)?;
    interrupts::enable(irq)?;
    cpu::irq_enable();
    interrupts::raise_self(irq)?; // my_handler runs right about now
}
```

That's more or less exactly what `kernel/src/selftest/irq_test.rs` does. If you ever think you broke interrupts, flip
`DEV_IRQ_SELFTEST` in `main.rs` and look at what it says.

### Other cores

`interrupts::raise_on(irq, IpiTarget::Cpu(id))` (or `IpiTarget::AllOthers`) triggers the interrupt on other cores. The
target has to have run `init_this_cpu()`, which is also how the controller learns how to reach it (the GIC records the
core's CPU interface bit, and the APIC its APIC id). Asking for a core that isn't up gives `IrqError::CpuOffline`.

The kernel uses the last three software interrupts itself, through `runtime::ipi`: waking a core to reschedule, stopping
every other core when something fatal happens, and invalidating TLB entries on x86_64 (`invlpg` only reaches the core
that runs it, the ARM maintenance instructions we use already reach all of them). Every core has to enable those lines for
itself with `ipi::init_this_cpu()`, since the enable bits for software and private interrupts are per core on the GIC.
Don't use software interrupts 13 to 15 for your own things.

## Something went wrong :(

- `IrqError::NoController`: no controller driver bound. On ARM, there's no GIC driver for that device tree (GICv2 and GICv3/v4
  are supported). On x86_64, there's no MADT, or no I/O APIC in it.
- `interrupts::unhandled_count()`: how many interrupts fired on a line with no handler.
- `interrupts::spurious_count()`: how many times the controller said "nothing is pending" when the CPU got an
  interrupt.

## Writing a controller driver

If you're adding support for a new interrupt controller, you implement the `InterruptController` trait instead of
`Serial`. It's the same 3 steps as the driver doc, `init` function and everything, except you register it with
the `InterruptController` kind

The trait is small. It can enable/disable/configure a line, acknowledge the interrupt that's being delivered, and
signal the end of it. Read `GicV2` to see a full example. Controllers that don't show up in a device tree, like the
APIC on x86_64, register themselves from their own init code instead, and the driver core installs them the same way.

### TODO for this system

These are just notes for myself, you don't need to look at them

- Every interrupt is sent to the boot core. `set_affinity` works on the GIC, not on x86_64.
- MSI-X works on x86_64 only (ARM needs the GIC ITS). No plain MSI, and no INTx on x86_64 (needs `_PRT`).
- GICv3: no LPIs or ITS yet, and no extended SPI/PPI ranges.

That's about it. You're gonna have to look at the code for the rest, here are some links to help

[Interrupt service](/dx-kcore/src/runtime/interrupts.rs)

[InterruptController](/dx-platform/src/device/class/interrupt_controller.rs)

[IrqSpinLock](/dx-arch/src/sync.rs)

[CPU interrupt control](/dx-arch/src/arch/x86_64/cpu.rs)

[GICv2 driver](/dx-platform/src/drivers/arm/gic_v2.rs)

[GICv3 driver](/dx-platform/src/drivers/arm/gic_v3.rs)

[x86_64 APIC](/dx-platform/src/drivers/x86/apic.rs)

[Self-test](/kernel/src/selftest/irq_test.rs)