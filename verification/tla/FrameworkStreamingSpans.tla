---- MODULE FrameworkStreamingSpans ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/streaming-spans.ts:44-184
\* - packages/webui-framework/src/streaming-coordinator.ts:285-419
\* - packages/webui-framework/src/streaming-deferred.ts:255-290, 358-375

VARIABLES span, b1, b2, host, terminal

\* Span S has 2 deferred updatable child boundaries B1 and B2.
\* span: state ("open" | "parked" | "unparked"), pendingDef (0..2), mirrorPending (0..2), mirrorHasPatch, mirrorActive
\* host: state ("waiting" | "definedWait" | "hydrated"), gotPatch
Init ==
  /\ span = [state |-> "open", pendingDef |-> 0, mirrorExists |-> FALSE, mirrorPending |-> 0, mirrorHasPatch |-> FALSE, mirrorActive |-> FALSE]
  /\ b1 = [committed |-> FALSE, updatable |-> FALSE]
  /\ b2 = [committed |-> FALSE, updatable |-> FALSE]
  /\ host = [state |-> "waiting", defined |-> FALSE, gotPatch |-> FALSE]
  /\ terminal = FALSE

\* Span S completes its synchronous range with pendingDeferred = 2 -> parks
ParkSpan ==
  /\ span.state = "open"
  /\ span' = [span EXCEPT !.state = "parked", !.pendingDef = 2]
  /\ UNCHANGED <<b1, b2, host, terminal>>

\* Host custom element can become defined at any time
DefineHost ==
  /\ ~host.defined
  /\ host' = [host EXCEPT !.defined = TRUE]
  /\ UNCHANGED <<span, b1, b2, terminal>>

\* Deferred updatable boundary B1 commits
CommitB1 ==
  /\ span.state = "parked" /\ ~b1.committed /\ ~terminal
  /\ b1' = [committed |-> TRUE, updatable |-> TRUE]
  /\ LET rem == span.pendingDef - 1
         mPending == IF span.mirrorExists THEN span.mirrorPending ELSE 1
         mActive == IF span.mirrorExists THEN span.mirrorActive ELSE TRUE IN
     IF rem > 0 THEN
       /\ span' = [state |-> "parked", pendingDef |-> rem, mirrorExists |-> TRUE,
                   mirrorPending |-> mPending, mirrorHasPatch |-> span.mirrorHasPatch, mirrorActive |-> mActive]
       /\ UNCHANGED host
     ELSE
       \* Unpark! activateRootsBetween(host, null, state, mirror)
       IF host.defined THEN
         /\ host' = [host EXCEPT !.state = "hydrated", !.gotPatch = host.gotPatch \/ span.mirrorHasPatch]
         /\ span' = [state |-> "unparked", pendingDef |-> 0, mirrorExists |-> TRUE,
                     mirrorPending |-> mPending - 1, mirrorHasPatch |-> IF mPending - 1 = 0 THEN FALSE ELSE span.mirrorHasPatch, mirrorActive |-> mActive]
       ELSE
         \* Stashes pending record (mirrorPending++), then activateRootsBetween decrements mirrorPending-- (net unchanged = 1)
         /\ host' = [host EXCEPT !.state = "definedWait"]
         /\ span' = [state |-> "unparked", pendingDef |-> 0, mirrorExists |-> TRUE,
                     mirrorPending |-> mPending, mirrorHasPatch |-> span.mirrorHasPatch, mirrorActive |-> mActive]
  /\ UNCHANGED <<b2, terminal>>

\* Deferred updatable boundary B2 commits
CommitB2 ==
  /\ span.state = "parked" /\ ~b2.committed /\ ~terminal
  /\ b2' = [committed |-> TRUE, updatable |-> TRUE]
  /\ LET rem == span.pendingDef - 1
         mPending == IF span.mirrorExists THEN span.mirrorPending ELSE 1
         mActive == IF span.mirrorExists THEN span.mirrorActive ELSE TRUE IN
     IF rem > 0 THEN
       /\ span' = [state |-> "parked", pendingDef |-> rem, mirrorExists |-> TRUE,
                   mirrorPending |-> mPending, mirrorHasPatch |-> span.mirrorHasPatch, mirrorActive |-> mActive]
       /\ UNCHANGED host
     ELSE
       IF host.defined THEN
         /\ host' = [host EXCEPT !.state = "hydrated", !.gotPatch = host.gotPatch \/ span.mirrorHasPatch]
         /\ span' = [state |-> "unparked", pendingDef |-> 0, mirrorExists |-> TRUE,
                     mirrorPending |-> mPending - 1, mirrorHasPatch |-> IF mPending - 1 = 0 THEN FALSE ELSE span.mirrorHasPatch, mirrorActive |-> mActive]
       ELSE
         /\ host' = [host EXCEPT !.state = "definedWait"]
         /\ span' = [state |-> "unparked", pendingDef |-> 0, mirrorExists |-> TRUE,
                     mirrorPending |-> mPending, mirrorHasPatch |-> span.mirrorHasPatch, mirrorActive |-> mActive]
  /\ UNCHANGED <<b1, terminal>>

\* State update arrives for B1
StateUpdateB1 ==
  /\ b1.updatable /\ ~terminal
  /\ span.mirrorExists
  /\ IF host.state = "hydrated" THEN
       /\ host' = [host EXCEPT !.gotPatch = TRUE]
       /\ UNCHANGED span
     ELSE
       /\ span' = [span EXCEPT !.mirrorHasPatch = IF span.mirrorPending > 0 THEN TRUE ELSE span.mirrorHasPatch]
       /\ UNCHANGED host
  /\ UNCHANGED <<b1, b2, terminal>>

\* Late activation when host becomes defined after unpark
LateActivateHost ==
  /\ host.state = "definedWait" /\ host.defined
  /\ host' = [host EXCEPT !.state = "hydrated", !.gotPatch = host.gotPatch \/ span.mirrorHasPatch]
  /\ span' = [span EXCEPT !.mirrorPending = span.mirrorPending - 1,
                          !.mirrorHasPatch = IF span.mirrorPending - 1 = 0 THEN FALSE ELSE span.mirrorHasPatch]
  /\ UNCHANGED <<b1, b2, terminal>>

\* Terminal record commits (only allowed when openSpans.size === 0 -> span.state = "unparked")
CommitTerminal ==
  /\ ~terminal /\ span.state = "unparked"
  /\ terminal' = TRUE
  /\ b1' = [b1 EXCEPT !.updatable = FALSE]
  /\ b2' = [b2 EXCEPT !.updatable = FALSE]
  \* clearUpdatableBoundaries(preservePendingPatches=true): preserves mirrorHasPatch if mirrorPending > 0
  /\ span' = [span EXCEPT !.mirrorActive = FALSE,
                          !.mirrorHasPatch = IF span.mirrorPending > 0 THEN span.mirrorHasPatch ELSE FALSE]
  /\ UNCHANGED host

Next ==
  \/ ParkSpan \/ DefineHost \/ CommitB1 \/ CommitB2
  \/ StateUpdateB1 \/ LateActivateHost \/ CommitTerminal

MirrorPendingValid == span.mirrorPending >= 0 /\ (host.state = "hydrated" => span.mirrorPending = 0)
PatchNotLeakedAfterHydrate == (host.state = "hydrated" => ~span.mirrorHasPatch)
====
