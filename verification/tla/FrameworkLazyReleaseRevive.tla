---- MODULE FrameworkLazyReleaseRevive ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/lazy-runtime.ts:163-271, 410-495
\* - packages/webui-framework/src/template-cache.ts:186-210

VARIABLES rt, lazy, flags

Init ==
  /\ rt = [tplResident |-> FALSE, invBit |-> FALSE, epoch |-> 0]
  /\ lazy = [regState |-> "none", regEpoch |-> 0, relState |-> "none", weakAlive |-> FALSE]
  /\ flags = [unready |-> FALSE, installing |-> FALSE, viewOpen |-> FALSE, armSkippedUnready |-> FALSE]

\* load() (lazy-runtime.ts:199) calls resolve(region, undefined, true) -> revive(region) which ALWAYS deletes released[region]
InstallPublish ==
  /\ ~flags.installing
  /\ (flags.unready \/ (~rt.tplResident /\ ~(lazy.relState = "released" /\ lazy.weakAlive)))
  /\ rt' = [rt EXCEPT !.tplResident = TRUE]
  /\ lazy' = IF ~flags.unready /\ lazy.relState = "released"
             THEN [lazy EXCEPT !.relState = "none", !.weakAlive = FALSE]
             ELSE lazy
  /\ flags' = [flags EXCEPT !.unready = TRUE, !.installing = TRUE]

InstallSucceed ==
  /\ flags.installing
  /\ rt' = [rt EXCEPT !.invBit = TRUE]
  /\ lazy' = [lazy EXCEPT !.regState = "registered", !.regEpoch = rt.epoch]
  /\ flags' = [flags EXCEPT !.unready = FALSE, !.installing = FALSE]

InstallFailTransient ==
  /\ flags.installing
  /\ flags' = [flags EXCEPT !.installing = FALSE]
  /\ UNCHANGED <<rt, lazy>>

ArmPrefetchTrigger ==
  /\ flags' = IF rt.tplResident /\ flags.unready /\ ~flags.installing
              THEN [flags EXCEPT !.armSkippedUnready = TRUE]
              ELSE flags
  /\ UNCHANGED <<rt, lazy>>

OpenView ==
  /\ rt.tplResident /\ ~flags.unready /\ ~flags.installing /\ ~flags.viewOpen
  /\ flags' = [flags EXCEPT !.viewOpen = TRUE]
  /\ UNCHANGED <<rt, lazy>>

CloseView ==
  /\ flags.viewOpen
  /\ flags' = [flags EXCEPT !.viewOpen = FALSE]
  /\ UNCHANGED <<rt, lazy>>

ReleaseInactive ==
  /\ ~flags.viewOpen
  /\ lazy.regState = "registered"
  /\ IF lazy.regEpoch = rt.epoch /\ rt.tplResident THEN
       /\ rt' = [rt EXCEPT !.tplResident = FALSE, !.invBit = FALSE]
       /\ lazy' = [lazy EXCEPT !.regState = "none", !.relState = "released", !.weakAlive = TRUE]
     ELSE
       /\ lazy' = [lazy EXCEPT !.regState = "none"]
       /\ UNCHANGED rt
  /\ UNCHANGED flags

GcWeakRef ==
  /\ lazy.relState = "released" /\ lazy.weakAlive
  /\ lazy' = [lazy EXCEPT !.weakAlive = FALSE]
  /\ UNCHANGED <<rt, flags>>

Revive ==
  /\ lazy.relState = "released"
  /\ IF lazy.weakAlive THEN
       /\ rt' = [rt EXCEPT !.tplResident = TRUE, !.invBit = TRUE]
       /\ lazy' = [regState |-> "registered", regEpoch |-> rt.epoch, relState |-> "none", weakAlive |-> FALSE]
     ELSE
       /\ lazy' = [lazy EXCEPT !.relState = "none"]
       /\ UNCHANGED rt
  /\ UNCHANGED flags

CollectTemplates ==
  /\ rt.epoch < 2
  /\ ~flags.installing
  /\ rt' = [tplResident |-> FALSE, invBit |-> FALSE, epoch |-> rt.epoch + 1]
  /\ UNCHANGED <<lazy, flags>>

Next ==
  \/ InstallPublish \/ InstallSucceed \/ InstallFailTransient
  \/ ArmPrefetchTrigger \/ OpenView \/ CloseView
  \/ ReleaseInactive \/ GcWeakRef \/ Revive \/ CollectTemplates

InvBitImpliesResident == rt.invBit => rt.tplResident
RegAndRelDisjoint == ~(lazy.regState = "registered" /\ lazy.relState = "released")
ArmDoesNotSkipUnready == ~flags.armSkippedUnready
====
