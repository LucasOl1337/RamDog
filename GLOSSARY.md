# RamDog

RamDog is a native process manager that answers "who is using my machine?" by grouping processes by app, accounting for real shared memory, tracing process origins, and controlling runaway or idle workloads safely.

## Language

### Processes & Identity

**Process**:
A single running OS task identified by a PID and start time, carrying its own CPU, memory, GPU, and disk readings.
_Avoid_: Task, entry, item

**App Group**:
All **Processes** belonging to the same logical application (such as a browser, Electron app, AI agent session, or runtime project) folded into a single row with summed resources.
_Avoid_: Cluster, bucket, bundle

**Origin**:
The human-readable launcher, terminal, coding agent, editor, or script that started a **Process**, resolved across parent chains and inherited environment even after the parent exits.
_Avoid_: Source, creator, starter

**Lineage**:
The ownership relationship of a **Process** to the active session: protected system task, background daemon, session app, owned helper, or **Leftover**.
_Avoid_: Hierarchy, tree owner

**Leftover**:
A **Process** whose **Origin** or parent shell has exited, leaving it orphaned under the init or session manager while still consuming CPU or memory.
_Avoid_: Straggler, stray, runaway

**Zombie**:
A terminated **Process** still occupying a process-table slot because its parent has not reaped its exit status.
_Avoid_: Dead process, defunct entry

### Safety & Control

**Protection Policy**:
The single set of rules deciding whether a **Process** cannot be closed or killed because it is session-critical, user-locked, or RamDog itself.
_Avoid_: Lock check, critical list, guard

**Addon Action**:
A side effect requested by a tool view (closing **Processes**, showing a notification, or persisting preferences) and executed centrally under the **Protection Policy**.
_Avoid_: Out event, callback, command

### Views & Accounting

**Snapshot**:
A single point-in-time capture of all live **Processes**, system memory and CPU totals, GPU telemetry, and open desktop windows.
_Avoid_: Sample, tick, frame state

**Process Table**:
The stateful view model that indexes a **Snapshot**, filters and sorts **Processes** or **App Groups**, freezes row order under the pointer, and reconciles live changes without jumping rows.
_Avoid_: Row list, grid model, cache

**System Row**:
A synthetic row interleaved into the **Process Table** to account for memory held outside user processes (such as kernel buffers, zram, tmpfs, or swap) so column totals match the top meter.
_Avoid_: Extra row, virtual row

**CPU Gap**:
The difference between the machine-wide CPU meter and the sum of currently listed **Processes**, attributed to short-lived child processes, kernel work, or processes born while the **Process Table** is frozen.
_Avoid_: Missing CPU, remainder, unlisted CPU

**Idle App**:
An open application tracked over time by the Free Up view and classified as *can close*, *maybe*, or *in use* based on window focus, CPU, and **Lineage**.
_Avoid_: Unused app, stale app

**Heat Tracker**:
The sliding-window monitor that measures recent per-process CPU burn and identifies sustained **Leftovers** heating the machine.
_Avoid_: Thermal monitor, CPU watcher
