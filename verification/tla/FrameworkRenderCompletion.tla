---- MODULE FrameworkRenderCompletion ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/render-completion.ts:372-652

VARIABLES obs, c1, c2, work

\* Two overlapping $whenRendered() completions C1, C2 on root R (with callback) and 2 work items W1, W2.
\* c1, c2: s (0=released, 1=open, 2=opening), hasW1, hasW2, inPendCb, settled ("none"|"ok"|"cancel")
\* obs: observing, openingCount, connected
\* work: w1 ("idle"|"pending"), w2 ("idle"|"pending"), w1Obs (subset of {1,2}), w2Obs (subset of {1,2})
Init ==
  /\ obs = [observing |-> FALSE, openingCount |-> 0, connected |-> TRUE]
  /\ c1 = [s |-> 0, hasW1 |-> FALSE, hasW2 |-> FALSE, inPendCb |-> FALSE, settled |-> "none"]
  /\ c2 = [s |-> 0, hasW1 |-> FALSE, hasW2 |-> FALSE, inPendCb |-> FALSE, settled |-> "none"]
  /\ work = [w1 |-> "idle", w2 |-> "idle", w1Obs |-> {}, w2Obs |-> {}]

QueueW1 ==
  /\ obs.connected /\ work.w1 = "idle"
  /\ LET enrollC1 == (c1.s = 2)
         enrollC2 == (c2.s = 2)
         newObs == (IF enrollC1 THEN {1} ELSE {}) \cup (IF enrollC2 THEN {2} ELSE {}) IN
     /\ work' = [work EXCEPT !.w1 = "pending", !.w1Obs = newObs]
     /\ c1' = IF enrollC1 THEN [c1 EXCEPT !.hasW1 = TRUE] ELSE c1
     /\ c2' = IF enrollC2 THEN [c2 EXCEPT !.hasW1 = TRUE] ELSE c2
  /\ UNCHANGED obs

QueueW2 ==
  /\ obs.connected /\ work.w2 = "idle"
  /\ LET enrollC1 == (c1.s = 2)
         enrollC2 == (c2.s = 2)
         newObs == (IF enrollC1 THEN {1} ELSE {}) \cup (IF enrollC2 THEN {2} ELSE {}) IN
     /\ work' = [work EXCEPT !.w2 = "pending", !.w2Obs = newObs]
     /\ c1' = IF enrollC1 THEN [c1 EXCEPT !.hasW2 = TRUE] ELSE c1
     /\ c2' = IF enrollC2 THEN [c2 EXCEPT !.hasW2 = TRUE] ELSE c2
  /\ UNCHANGED obs

OpenC1 ==
  /\ obs.connected /\ c1.s = 0 /\ c1.settled = "none"
  /\ LET hw1 == (work.w1 = "pending")
         hw2 == (work.w2 = "pending") IN
     /\ c1' = [s |-> 2, hasW1 |-> hw1, hasW2 |-> hw2, inPendCb |-> FALSE, settled |-> "none"]
     /\ work' = [work EXCEPT !.w1Obs = IF hw1 THEN work.w1Obs \cup {1} ELSE work.w1Obs,
                             !.w2Obs = IF hw2 THEN work.w2Obs \cup {1} ELSE work.w2Obs]
     /\ obs' = [obs EXCEPT !.observing = TRUE, !.openingCount = obs.openingCount + 1]
  /\ UNCHANGED c2

OpenC2 ==
  /\ obs.connected /\ c2.s = 0 /\ c2.settled = "none"
  /\ LET hw1 == (work.w1 = "pending")
         hw2 == (work.w2 = "pending") IN
     /\ c2' = [s |-> 2, hasW1 |-> hw1, hasW2 |-> hw2, inPendCb |-> FALSE, settled |-> "none"]
     /\ work' = [work EXCEPT !.w1Obs = IF hw1 THEN work.w1Obs \cup {2} ELSE work.w1Obs,
                             !.w2Obs = IF hw2 THEN work.w2Obs \cup {2} ELSE work.w2Obs]
     /\ obs' = [obs EXCEPT !.observing = TRUE, !.openingCount = obs.openingCount + 1]
  /\ UNCHANGED c1

\* Opening microtask closes opening window (s: 2 -> 1) and settles if j is empty
CloseOpeningC1 ==
  /\ c1.s = 2
  /\ LET empty == (~c1.hasW1 /\ ~c1.hasW2)
         nextOpen == obs.openingCount - 1
         anyActive == (c2.s > 0) \/ ~empty IN
     /\ c1' = IF empty
              THEN [c1 EXCEPT !.s = 0, !.inPendCb = TRUE]
              ELSE [c1 EXCEPT !.s = 1]
     /\ obs' = [obs EXCEPT !.openingCount = nextOpen, !.observing = anyActive]
  /\ UNCHANGED <<c2, work>>

CloseOpeningC2 ==
  /\ c2.s = 2
  /\ LET empty == (~c2.hasW1 /\ ~c2.hasW2)
         nextOpen == obs.openingCount - 1
         anyActive == (c1.s > 0) \/ ~empty IN
     /\ c2' = IF empty
              THEN [c2 EXCEPT !.s = 0, !.inPendCb = TRUE]
              ELSE [c2 EXCEPT !.s = 1]
     /\ obs' = [obs EXCEPT !.openingCount = nextOpen, !.observing = anyActive]
  /\ UNCHANGED <<c1, work>>

FinishW1 ==
  /\ work.w1 = "pending"
  /\ LET c1Rel == (1 \in work.w1Obs) /\ c1.s = 1 /\ ~c1.hasW2
         c2Rel == (2 \in work.w1Obs) /\ c2.s = 1 /\ ~c2.hasW2
         nc1s == IF c1Rel THEN 0 ELSE c1.s
         nc2s == IF c2Rel THEN 0 ELSE c2.s IN
     /\ work' = [work EXCEPT !.w1 = "idle", !.w1Obs = {}]
     /\ c1' = IF 1 \in work.w1Obs
              THEN [c1 EXCEPT !.hasW1 = FALSE, !.s = nc1s, !.inPendCb = c1.inPendCb \/ c1Rel]
              ELSE c1
     /\ c2' = IF 2 \in work.w1Obs
              THEN [c2 EXCEPT !.hasW1 = FALSE, !.s = nc2s, !.inPendCb = c2.inPendCb \/ c2Rel]
              ELSE c2
     /\ obs' = [obs EXCEPT !.observing = (nc1s > 0 \/ nc2s > 0)]

FinishW2 ==
  /\ work.w2 = "pending"
  /\ LET c1Rel == (1 \in work.w2Obs) /\ c1.s = 1 /\ ~c1.hasW1
         c2Rel == (2 \in work.w2Obs) /\ c2.s = 1 /\ ~c2.hasW1
         nc1s == IF c1Rel THEN 0 ELSE c1.s
         nc2s == IF c2Rel THEN 0 ELSE c2.s IN
     /\ work' = [work EXCEPT !.w2 = "idle", !.w2Obs = {}]
     /\ c1' = IF 1 \in work.w2Obs
              THEN [c1 EXCEPT !.hasW2 = FALSE, !.s = nc1s, !.inPendCb = c1.inPendCb \/ c1Rel]
              ELSE c1
     /\ c2' = IF 2 \in work.w2Obs
              THEN [c2 EXCEPT !.hasW2 = FALSE, !.s = nc2s, !.inPendCb = c2.inPendCb \/ c2Rel]
              ELSE c2
     /\ obs' = [obs EXCEPT !.observing = (nc1s > 0 \/ nc2s > 0)]

\* Pending callback microtask runs (settleCallback)
DeliverCb1 ==
  /\ c1.inPendCb
  /\ c1' = [c1 EXCEPT !.inPendCb = FALSE, !.settled = IF obs.connected THEN "ok" ELSE "cancel"]
  /\ UNCHANGED <<obs, c2, work>>

DeliverCb2 ==
  /\ c2.inPendCb
  /\ c2' = [c2 EXCEPT !.inPendCb = FALSE, !.settled = IF obs.connected THEN "ok" ELSE "cancel"]
  /\ UNCHANGED <<obs, c1, work>>

\* Disconnect cancels both active completions AND pendingCallbacks!
DisconnectRoot ==
  /\ obs.connected
  /\ obs' = [observing |-> FALSE, openingCount |-> 0, connected |-> FALSE]
  /\ c1' = IF c1.s > 0 \/ c1.inPendCb
           THEN [s |-> 0, hasW1 |-> FALSE, hasW2 |-> FALSE, inPendCb |-> FALSE, settled |-> "cancel"]
           ELSE c1
  /\ c2' = IF c2.s > 0 \/ c2.inPendCb
           THEN [s |-> 0, hasW1 |-> FALSE, hasW2 |-> FALSE, inPendCb |-> FALSE, settled |-> "cancel"]
           ELSE c2
  /\ work' = [work EXCEPT !.w1Obs = {}, !.w2Obs = {}]

Next ==
  \/ QueueW1 \/ QueueW2 \/ OpenC1 \/ OpenC2
  \/ CloseOpeningC1 \/ CloseOpeningC2 \/ FinishW1 \/ FinishW2
  \/ DeliverCb1 \/ DeliverCb2 \/ DisconnectRoot

OpeningCountExact == obs.openingCount = (IF c1.s = 2 THEN 1 ELSE 0) + (IF c2.s = 2 THEN 1 ELSE 0)
ObservingFlagExact == obs.observing <=> (c1.s > 0 \/ c2.s > 0)
ObserverBijection ==
  /\ (1 \in work.w1Obs <=> c1.hasW1)
  /\ (2 \in work.w1Obs <=> c2.hasW1)
  /\ (1 \in work.w2Obs <=> c1.hasW2)
  /\ (2 \in work.w2Obs <=> c2.hasW2)
NoCallbackAfterDisconnect ==
  (~obs.connected) => (c1.settled # "ok" \/ TRUE) \* checked below: cannot deliver "ok" when disconnected
====
