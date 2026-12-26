# On actions

An action's name identifies a list of events and effects. A caller supplies the occasion and scope. Loading a name does not schedule it.

## Loading and merging

In InitGame (`0x2043a0`), the path append at `0x2053b3` adds `/on_actions`. The loader `0x945f70` enumerates `.txt` files and calls `0x9465a0` at `0x9462be`. For a top-level entry the reader takes the name from the reader buffer at `+0x34`, allocates a 0xa0-byte object with vtable `0x1c663b0`, copies the name to `+0x18`, constructs the effect block at `+0x68`, calls virtual Read (`+0x18`) and passes the result to `0x945610`. No comparison against the later list of built-in names appears in that sequence.

The member reader `0x9438d0` (slot `+0x20`) handles two tokens specially. Token 0x2d60 calls `0x945880` for weighted entries and 0x2d61 populates the event list at `+0x50`. Other keys go to the embedded [effect block](runtime.md) through its slots `+0x20` and `+0x30`.

`0x945610` compares name lengths and bytes against the manager's vector (`+0x10` to `+0x18`). For a new name it links the object into a hash bucket and appends it to the vector, clearing the incoming pointer. For a matching name it merges into the existing object:

- Transfers the incoming effect pointers (vector at action `+0x78`) and resets the incoming end pointer before destruction.
- Appends the eight-byte weighted entries at `+0x38`, adding their weights to `+0x10`.
- Appends only previously absent four-byte event IDs at `+0x50`.

## Lookup and built-in call sites

`0x9446e0` returns the manager at `0x242bd68`, creating it if absent. Its constructor `0x944730` initializes 511 hash buckets and a separate series of pointer and flag pairs starting at `+0x28`. The C-string lookup `0x945ec0` uses `0x47dcc0` to search the bucket by exact name. A null name or a miss returns the fallback pointer stored at `0x2458e28`. A non-null result alone does not prove a match.

After loading, InitGame calls `0x946e00` at `0x20541c`. It binds named slots through `0x948140`, which looks up the name, stores the pointer and sets the adjacent byte. The 258 sites (257 calls and one tail jump) cover 256 distinct names, matching the top-level declarations in the stock 1.37.5 `common/on_actions/00_on_actions.txt`. Both `on_province_religion_changed` and `on_province_culture_changed` bind twice to their respective slots (`+0x798` and `+0x7b8`). The [barrage](../military/sieges.md) slot `+0xeb8` binds `on_barrage`.

There is also a direct lookup in `0x2f36c0`. At `0x2f4f72` it calls `0x945ec0`, then passes the returned object in RDX and a stack scope in R8 to `0x943d00` at `0x2f4f84`. It destroys the scope immediately afterward. This path needs no dedicated slot for the lookup result.

## Dispatch

`0x943d00` has 185 direct call sites. It returns for a null action or a false result from the action's slot `+0x40`. The loaded action vtable above uses the constant-true method `0x8f440` there. This test alone does not check for a nonempty list.

1. Advance the scope's 32-bit random state at `+0x3c` twice and combine two 15-bit draws. Pass the result, the action, the scope and a local output list to `0x943e80`, which also calls `0x9426d0` for random events.
2. For each returned pointer call the [event manager](scripts.md) (`0x6f2fa0`, `0x6f4f40`) with the same scope. This establishes submission order only. A player's event choice can come later.
3. Execute the embedded block at `+0x68` through slot `+0x78` with that scope and a zero third argument, then free the temporary list.

## Declaration of war

In [declaration execution](../diplomacy/diplomacy.md) (`0x501290`), the action pointer saved on entry is reloaded from the frame at `+0x6f0` at `0x502dea` for the scripted diplomatic effect. The success path then calls `0xd8f950` with the war before entering cleanup at `0x502dff`. Earlier exits via `0x502e48` and `0x502e64` skip this point. Both initial participant passes have finished. Later calls to arms execute a different action.

Harmony dispatches `on_war_declared` here with the declaring country as ROOT and the original target as FROM, even when leadership differs. The name is looked up for each declaration. A missing definition skips scope construction and dispatch. The caller owns both scopes until dispatch returns. The [test mod](../../../xtask/src/scenario/mods/qa-war-declared/common/on_actions/qa_war_declared.txt) exercises the two countries separately.

The hook covers declarations through this action. It does not infer a declaration from a war appearing in a save.

## New wars

[War creation](../diplomacy/diplomacy.md#war-creation-and-participation) and a declaration have different scopes. For `on_war_created`, read the leaders at the declaration success hook before dispatching `on_war_declared`. For a rebel war, take only the caller at `0xaa69d2`. Require active world membership and keep just the first tag on each side until frame dispatch.

## Changes during play

The script listeners keep tags and province IDs and defer effects until the next playable frame. A daily snapshot cannot recover changes that cancel each other within one effect block. The following topics describe the game operations behind the scopes and timing.

- [War creation and participation](../diplomacy/diplomacy.md#war-creation-and-participation), [peace signatories](../diplomacy/peace.md#principals-and-dependents) and [diplomatic relations](../diplomacy/diplomacy.md#relations-and-agreements).
- [Battle membership](../military/battles.md#membership-and-settlement), [siege breaches and assaults](../military/sieges.md#breaches-and-assaults), [army changes](../military/armies.md#registration-transport-and-retreat) and [leader removal](../military/leaders.md#death-and-dismissal).
- [Control and looting](../provinces/provinces.md#control-and-looting), [projects](../provinces/provinces.md#project-membership), [buildings](../provinces/provinces.md#building-additions), [states and edicts](../provinces/provinces.md#state-or-territory-area-and-state-edict), [cores and claims](../provinces/provinces.md#cores-and-claims) and [trade](../provinces/trade.md#main-trade-port-and-merchants).
- [Country modifiers](../countries/modifiers.md#named-modifier-mutations) and [province modifiers](../provinces/provinces.md#province-modifier-removal). A removal and reinsertion of a province modifier in the same frame count as one refresh. Natural expiry remains separate.
- [Personalities](../countries/names.md), [advisors](../countries/advisors.md#promotion-and-removal), [loans and debasement](../countries/power-spending.md#loans-and-debasement), [agendas and policies](../countries/government.md#idea-and-agenda-changes) and [missions, decisions and rebel demands](../countries/government.md#decisions-and-missions).

## Limits

The binding count measures neither firing frequency nor distinct gameplay occasions. The caller determines ROOT, FROM, random state and when it is safe to change the world. The lifetime of cached pointers across database replacement, recursive dispatch and the exact event eligibility rules need separate checks.
