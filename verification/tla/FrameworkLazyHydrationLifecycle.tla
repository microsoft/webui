---- MODULE FrameworkLazyHydrationLifecycle ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/lazy-hydration-coordinator.ts:76-235, 336-392
\* - packages/webui-framework/src/lifecycle.ts:47-189

VARIABLES lc, coord, t1, t2

Init ==
  /\ lc = [pending |-> 0, started |-> FALSE, completed |-> FALSE, docReady |-> FALSE, badComplete |-> FALSE]
  /\ coord = [batchActive |-> FALSE, contPending |-> FALSE, gateActive |-> FALSE, gateSealed |-> FALSE, initCount |-> 0]
  /\ t1 = "init"
  /\ t2 = "init"

ObserveT1 ==
  /\ t1 = "init"
  /\ t1' = "observed"
  /\ IF ~coord.gateSealed /\ ~lc.docReady THEN
       /\ coord' = [coord EXCEPT !.initCount = coord.initCount + 1, !.gateActive = TRUE]
       /\ lc' = IF ~coord.gateActive
                THEN [lc EXCEPT !.pending = lc.pending + 1, !.started = TRUE]
                ELSE lc
     ELSE
       UNCHANGED <<coord, lc>>
  /\ UNCHANGED t2

ObserveT2 ==
  /\ t2 = "init"
  /\ t2' = "observed"
  /\ IF ~coord.gateSealed /\ ~lc.docReady THEN
       /\ coord' = [coord EXCEPT !.initCount = coord.initCount + 1, !.gateActive = TRUE]
       /\ lc' = IF ~coord.gateActive
                THEN [lc EXCEPT !.pending = lc.pending + 1, !.started = TRUE]
                ELSE lc
     ELSE
       UNCHANGED <<coord, lc>>
  /\ UNCHANGED t1

IoNonIntersectingT1 ==
  /\ t1 = "observed"
  /\ coord.initCount > 0
  /\ LET nextInit == coord.initCount - 1
         closeGate == coord.gateActive /\ coord.gateSealed /\ nextInit = 0
         nextGate == IF closeGate THEN FALSE ELSE coord.gateActive
         nextPending == IF closeGate /\ lc.pending > 0 THEN lc.pending - 1 ELSE lc.pending
         fireComplete == ~lc.completed /\ lc.docReady /\ nextPending = 0 /\ lc.started
         bad == fireComplete /\ (coord.batchActive \/ nextGate \/ nextInit > 0) IN
     /\ coord' = [coord EXCEPT !.initCount = nextInit, !.gateActive = nextGate]
     /\ lc' = [lc EXCEPT !.pending = nextPending, !.completed = lc.completed \/ fireComplete, !.badComplete = lc.badComplete \/ bad]
  /\ UNCHANGED <<t1, t2>>

IoIntersectingBothYield ==
  /\ t1 = "observed" /\ t2 = "observed"
  /\ ~coord.contPending
  /\ LET nextInit == 0
         closeGate == coord.gateActive /\ coord.gateSealed
         nextGate == IF closeGate THEN FALSE ELSE coord.gateActive
         addBatch == IF coord.batchActive THEN 0 ELSE 1
         subGate == IF closeGate THEN 1 ELSE 0
         nextPending == lc.pending + addBatch - subGate IN
     /\ t1' = "hydrated"
     /\ t2' = "queued"
     /\ coord' = [batchActive |-> TRUE, contPending |-> TRUE, gateActive |-> nextGate, gateSealed |-> coord.gateSealed, initCount |-> nextInit]
     /\ lc' = [lc EXCEPT !.pending = nextPending, !.started = TRUE]

WakeClickT2 ==
  /\ t2 \in {"observed", "queued"}
  /\ t2' = "hydrated"
  /\ LET ownsBatch == ~coord.batchActive
         nextInit == IF t2 = "observed" /\ coord.initCount > 0 THEN coord.initCount - 1 ELSE coord.initCount
         closeGate == coord.gateActive /\ coord.gateSealed /\ nextInit = 0
         nextGate == IF closeGate THEN FALSE ELSE coord.gateActive
         nextPending == IF closeGate /\ lc.pending > 0 THEN lc.pending - 1 ELSE lc.pending
         nextStarted == lc.started \/ ownsBatch
         fireComplete == ~lc.completed /\ lc.docReady /\ nextPending = 0 /\ nextStarted
         bad == fireComplete /\ (coord.batchActive \/ nextGate \/ nextInit > 0) IN
     /\ coord' = [coord EXCEPT !.initCount = nextInit, !.gateActive = nextGate]
     /\ lc' = [lc EXCEPT !.pending = nextPending, !.started = nextStarted, !.completed = lc.completed \/ fireComplete, !.badComplete = lc.badComplete \/ bad]
  /\ UNCHANGED t1

DrainContinuation ==
  /\ coord.contPending
  /\ t2' = IF t2 = "queued" THEN "hydrated" ELSE t2
  /\ LET nextPending == IF coord.batchActive /\ lc.pending > 0 THEN lc.pending - 1 ELSE lc.pending
         fireComplete == ~lc.completed /\ lc.docReady /\ nextPending = 0 /\ lc.started
         bad == fireComplete /\ (coord.gateActive \/ coord.initCount > 0) IN
     /\ coord' = [coord EXCEPT !.contPending = FALSE, !.batchActive = FALSE]
     /\ lc' = [lc EXCEPT !.pending = nextPending, !.completed = lc.completed \/ fireComplete, !.badComplete = lc.badComplete \/ bad]
  /\ UNCHANGED t1

DomContentLoaded ==
  /\ ~lc.docReady
  /\ LET closeGate == coord.gateActive /\ coord.initCount = 0
         nextGate == IF closeGate THEN FALSE ELSE coord.gateActive
         nextPending == IF closeGate /\ lc.pending > 0 THEN lc.pending - 1 ELSE lc.pending
         fireComplete == ~lc.completed /\ nextPending = 0 /\ lc.started
         bad == fireComplete /\ (coord.batchActive \/ nextGate \/ coord.initCount > 0) IN
     /\ coord' = [coord EXCEPT !.gateSealed = IF coord.gateActive THEN TRUE ELSE coord.gateSealed, !.gateActive = nextGate]
     /\ lc' = [lc EXCEPT !.docReady = TRUE, !.pending = nextPending, !.completed = lc.completed \/ fireComplete, !.badComplete = lc.badComplete \/ bad]
  /\ UNCHANGED <<t1, t2>>

Next ==
  \/ ObserveT1 \/ ObserveT2 \/ IoNonIntersectingT1
  \/ IoIntersectingBothYield \/ WakeClickT2 \/ DrainContinuation \/ DomContentLoaded

PendingNeverNegative == lc.pending >= 0
NoPrematureCompletion == ~lc.badComplete
====
