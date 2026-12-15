# How the Scheduler Works

This file explains the scheduler (`dx-kcore/src/runtime/sched`) and how to use it from the rest of the kernel.

Keep in mind that this file may be outdated, so your best information source is the source code.

## In a nutshell

* A task is a kernel thread with its own stack. (A *process* - address space plus resources - will own tasks
  later. That isn't here (yet))
* Scheduling is preemptive round-robin. A task whose slice has ended loses the CPU if another one is
  waiting. A task also gives the CPU up by blocking (`WaitQueue`, `sleep`) or by `yield_now`.
* It is tickless: there is no periodic timer. A one-shot slice timer is armed only while tasks compete for a CPU
* A task that is not running is just a saved stack pointer. Switching swaps the callee-saved registers and the
  stack (`arch::context::switch`).
* Preemption happens at interrupt exit: the interrupt entry code has already saved everything of the interrupted
  task on its stack, so the scheduler only has to switch stacks inside `handle_interrupt` once the interrupt
  controller has been told the interrupt is over. No assembly knows the scheduler exists.

## Using it

```rust
use dx_kcore::runtime::sched::{self, WaitQueue};

pub fn somewhere() {
    // A task
    let handle = sched::spawn("name", || { /* runs on its own stack */ })?;
    handle.join();

    // Sleeping, yielding
    sched::sleep(Duration::from_millis(10));
    sched::yield_now();

    // Waiting for something an interrupt (or another task) does
    static QUEUE: WaitQueue = WaitQueue::new();
    static READY: AtomicBool = AtomicBool::new(false);

    // waiter
    QUEUE.wait_until(|| READY.load(Ordering::Acquire));
    // signaler: make the condition true FIRST, then notify
    READY.store(true, Ordering::Release);
    QUEUE.notify_one();
}
```

`notify_*` is safe in interrupt handlers. Waiting is not: `can_block()` says whether the current context may.

### A few rules of thumb

* Don't block in an interrupt handler, with interrupts masked, or while holding a lock. The blocking calls check
  `can_block()` and fall back to busy-waiting, so a mistake is slow rather than fatal - but it is still a mistake.
* `SpinLock` disables preemption while held, `IrqSpinLock` masks interrupts. Both are fine for short sections.
* The condition passed to `wait_until` runs with the queue's lock held and interrupts masked. Keep it short, do not
  block in it, and do not touch the same queue from it.
* Interrupt handlers run on the stack of whatever they interrupted, so task stacks need room for them. The default
  stack is 64 KiB (the work queue's worker gets 128 KiB because ACPICA's interpreter recurses deeply).
* Every stack has a canary at its bottom, checked on each switch away from the task. A trashed canary panics with the
  task's name. Real guard pages need an unmap in the MMU backend (`arch::mmu`) and are still to do.

## Testing

`kernel/src/selftest/sched_test.rs` runs at boot after `sched::start`: spawn/join, yielding, preemption of spinning
tasks, sleep accuracy and ordering, wait queues (including a wake-up from a timer callback and timeouts), the worker,
a ping-pong between two tasks (a single lost wake-up stalls it), and a randomized stress test mixing sleeps, yields,
timed waits, notifies and work submissions. `stats sched` in the shell shows the counters.

## The work queue

`work::submit` (callable from interrupt handlers) queues a closure and wakes the worker task, which runs the closures
one at a time, in order, in task context — they may block and sleep. `work::wait_idle` blocks until the queue has
drained (this is `AcpiOsWaitEventsComplete`); called from the worker itself it runs the remaining items inline
instead of waiting for itself.

## ACPICA

* `AcpiOsGetThreadId` returns the running task's id (the boot context is task 1, as before the scheduler existed).
* Semaphores (ACPICA's mutexes too) sleep on a wait queue and honor their timeouts.
* `AcpiOsSleep` sleeps. ACPICA releases its AML interpreter lock around it, so the worker can run AML
  meanwhile. Where the caller cannot sleep it waits without scheduling, as before.
* `AcpiOsAcquireLock` masks interrupts and now tells "this CPU already holds it" (a bug, panics) from "another CPU
  holds it" (wait).

