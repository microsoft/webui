---- MODULE FrameworkRenderScheduler ----
EXTENDS Naturals, Sequences
\* Traceable to:
\* - packages/webui-framework/src/render-scheduler.ts:26-84

VARIABLES sched, pend

\* Two render targets: e1, e2 (pend[i] = 0 if not pending, else 1-based index in 3-slot queue)
\* 3 slots allow exercising Enqueue1 -> Enqueue2 -> Flush1 -> Enqueue1 (re-enqueue after flush
\* leaves a tombstoned slot and appends at slot 3, matching render-scheduler.test.ts:97-110).
Init ==
  /\ sched = [scheduled |-> FALSE, batching |-> FALSE, cursor |-> 0, qLen |-> 0, q1 |-> 0, q2 |-> 0, q3 |-> 0, draining |-> FALSE]
  /\ pend = [e1 |-> 0, e2 |-> 0, dirty1 |-> FALSE, dirty2 |-> FALSE]

Enqueue1 ==
  /\ ~pend.dirty1 /\ sched.qLen < 3
  /\ IF pend.e1 = 0 THEN
       LET nl == sched.qLen + 1 IN
       /\ pend' = [pend EXCEPT !.e1 = nl, !.dirty1 = TRUE]
       /\ sched' = [sched EXCEPT !.qLen = nl,
                                 !.q1 = IF nl = 1 THEN 1 ELSE sched.q1,
                                 !.q2 = IF nl = 2 THEN 1 ELSE sched.q2,
                                 !.q3 = IF nl = 3 THEN 1 ELSE sched.q3,
                                 !.scheduled = TRUE]
     ELSE
       /\ pend' = [pend EXCEPT !.dirty1 = TRUE]
       /\ UNCHANGED sched

Enqueue2 ==
  /\ ~pend.dirty2 /\ sched.qLen < 3
  /\ IF pend.e2 = 0 THEN
       LET nl == sched.qLen + 1 IN
       /\ pend' = [pend EXCEPT !.e2 = nl, !.dirty2 = TRUE]
       /\ sched' = [sched EXCEPT !.qLen = nl,
                                 !.q1 = IF nl = 1 THEN 2 ELSE sched.q1,
                                 !.q2 = IF nl = 2 THEN 2 ELSE sched.q2,
                                 !.q3 = IF nl = 3 THEN 2 ELSE sched.q3,
                                 !.scheduled = TRUE]
     ELSE
       /\ pend' = [pend EXCEPT !.dirty2 = TRUE]
       /\ UNCHANGED sched

\* Synchronous flushRender(e1) (render-scheduler.ts:48-55)
Flush1 ==
  /\ pend.dirty1 /\ ~sched.draining
  /\ LET idx == pend.e1 IN
     /\ pend' = [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
     /\ sched' = [sched EXCEPT !.q1 = IF idx = 1 THEN 0 ELSE sched.q1,
                               !.q2 = IF idx = 2 THEN 0 ELSE sched.q2,
                               !.q3 = IF idx = 3 THEN 0 ELSE sched.q3]

\* Start drain() microtask
StartDrain ==
  /\ sched.scheduled /\ ~sched.draining
  /\ sched' = [sched EXCEPT !.draining = TRUE, !.batching = TRUE]
  /\ UNCHANGED pend

\* Drain one slot (either succeeds or throws!)
StepDrain(throws) ==
  /\ sched.draining
  /\ IF sched.cursor < sched.qLen THEN
       LET pos == sched.cursor + 1
           el == IF pos = 1 THEN sched.q1 ELSE IF pos = 2 THEN sched.q2 ELSE sched.q3
           nq1 == IF pos = 1 THEN 0 ELSE sched.q1
           nq2 == IF pos = 2 THEN 0 ELSE sched.q2
           nq3 == IF pos = 3 THEN 0 ELSE sched.q3
           nc == sched.cursor + 1 IN
       IF el = 0 THEN
         /\ sched' = [sched EXCEPT !.cursor = nc]
         /\ UNCHANGED pend
       ELSE IF throws THEN
         \* render() throws after finishRender(el); finally exits drain & reschedules if cursor < qLen
         LET done == (nc = sched.qLen) IN
         /\ pend' = IF el = 1 THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE] ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE]
         /\ sched' = [scheduled |-> ~done, batching |-> FALSE, cursor |-> IF done THEN 0 ELSE nc,
                      qLen |-> IF done THEN 0 ELSE sched.qLen,
                      q1 |-> IF done THEN 0 ELSE nq1, q2 |-> IF done THEN 0 ELSE nq2, q3 |-> IF done THEN 0 ELSE nq3,
                      draining |-> FALSE]
       ELSE
         /\ pend' = IF el = 1 THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE] ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE]
         /\ sched' = [sched EXCEPT !.cursor = nc, !.q1 = nq1, !.q2 = nq2, !.q3 = nq3]
     ELSE
       \* Loop finished -> finally compacts queue
       /\ sched' = [scheduled |-> FALSE, batching |-> FALSE, cursor |-> 0, qLen |-> 0, q1 |-> 0, q2 |-> 0, q3 |-> 0, draining |-> FALSE]
       /\ UNCHANGED pend

Next == Enqueue1 \/ Enqueue2 \/ Flush1 \/ StartDrain \/ \E t \in BOOLEAN : StepDrain(t)

\* Every dirty element is guaranteed to be scheduled or currently draining
DirtyImpliesScheduled == (pend.dirty1 \/ pend.dirty2) => (sched.scheduled \/ sched.draining)
\* When idle (not scheduled and not draining), queue is compacted and nothing is pending
IdleImpliesCompacted == (~sched.scheduled /\ ~sched.draining) => (sched.qLen = 0 /\ sched.cursor = 0 /\ pend.e1 = 0 /\ pend.e2 = 0)
\* No duplicate live element across any pair of queue slots
NoDuplicateSlots ==
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q2)
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q3)
  /\ ~(sched.q2 # 0 /\ sched.q2 = sched.q3)
====
