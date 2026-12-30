# Limiting a hat to some hosts

Status: implemented. The rules in full: [kernel design](../../specs/2026-09-26-kernel-design.md) §5.1, "Host list".

## Intent

A hat keeps one part of the owner's life apart. The owner wants to say that a
hat may be used only on chosen hosts, so that a wrong default or folder rule
cannot bring it to another one.

## Behaviour

- A hat is allowed on every host (the default) or on a list of at least one.
- Elsewhere it cannot be the default hat or have folder rules. Its sessions do
  not start, resume or move there. A running session goes on.
- A host that still uses the hat cannot be left out. The refusal says where it
  is used; nothing is changed for the owner.
- The hat new hosts get cannot be limited.

## Approaches

1. **Keep the configuration valid (chosen).** Rules, defaults and lists are
   checked against each other when saved, so resolution never yields a hat that
   is not allowed. Every way to start a session resolves its hat, so none needs
   its own check; the store only closes the race at the insert.
2. Check at each start. Leaves rules that never work, and each new way to start
   a session must remember the check.

## Not covered

A folder no rule covers still gets its host's default hat. Refusing such
folders on a host was offered to the owner and left out.
