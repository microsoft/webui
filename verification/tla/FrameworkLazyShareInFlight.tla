---- MODULE FrameworkLazyShareInFlight ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/lazy-prefetch-entry.ts:79-128 (shareInFlight)

VARIABLES inFlight, refs, settled, aborted, c1, c2

\* c1, c2 states: "idle", "waiting", "done", "aborted"
Init ==
  /\ inFlight = FALSE
  /\ refs = 0
  /\ settled = FALSE
  /\ aborted = FALSE
  /\ c1 = "idle"
  /\ c2 = "idle"

StartC1 ==
  /\ c1 = "idle"
  /\ IF ~inFlight \/ aborted THEN
       /\ inFlight' = TRUE
       /\ refs' = 1
       /\ settled' = FALSE
       /\ aborted' = FALSE
     ELSE
       /\ refs' = refs + 1
       /\ UNCHANGED <<inFlight, settled, aborted>>
  /\ c1' = "waiting"
  /\ UNCHANGED c2

StartC2 ==
  /\ c2 = "idle"
  /\ IF ~inFlight \/ aborted THEN
       /\ inFlight' = TRUE
       /\ refs' = 1
       /\ settled' = FALSE
       /\ aborted' = FALSE
     ELSE
       /\ refs' = refs + 1
       /\ UNCHANGED <<inFlight, settled, aborted>>
  /\ c2' = "waiting"
  /\ UNCHANGED c1

AbortC1 ==
  /\ c1 = "waiting"
  /\ c1' = "aborted"
  /\ refs' = refs - 1
  /\ IF refs - 1 = 0 /\ ~settled THEN
       /\ inFlight' = FALSE
       /\ aborted' = TRUE
     ELSE
       UNCHANGED <<inFlight, aborted>>
  /\ UNCHANGED <<settled, c2>>

AbortC2 ==
  /\ c2 = "waiting"
  /\ c2' = "aborted"
  /\ refs' = refs - 1
  /\ IF refs - 1 = 0 /\ ~settled THEN
       /\ inFlight' = FALSE
       /\ aborted' = TRUE
     ELSE
       UNCHANGED <<inFlight, aborted>>
  /\ UNCHANGED <<settled, c1>>

CompleteFetch ==
  /\ inFlight
  /\ ~settled
  /\ ~aborted
  /\ settled' = TRUE
  /\ inFlight' = FALSE
  /\ c1' = IF c1 = "waiting" THEN "done" ELSE c1
  /\ c2' = IF c2 = "waiting" THEN "done" ELSE c2
  /\ refs' = 0
  /\ UNCHANGED aborted

Next == StartC1 \/ StartC2 \/ AbortC1 \/ AbortC2 \/ CompleteFetch

RefsNonNegative == refs >= 0
NoAbortWhileWaiting == ~(aborted /\ (c1 = "waiting" \/ c2 = "waiting"))
RefsMatchWaiters == refs = (IF c1 = "waiting" THEN 1 ELSE 0) + (IF c2 = "waiting" THEN 1 ELSE 0)
====
