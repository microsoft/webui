---- MODULE FrameworkRenderScheduler ----
EXTENDS Naturals, Sequences
\* Traceable to:
\* - packages/webui-framework/src/render-scheduler.ts:21-98

VARIABLES sched, pend

\* Bounded re-entrant nesting depth (implementation caps at 32; 2 exercises nested
\* entry/exit, active-slot ownership, and depth-cap deferral exhaustively).
MaxDepth == 2

\* Stack frame tags matching the JS call stack of drain():
\*   "micro"  = outermost microtask drain() (single === undefined, batching = TRUE)
\*   "sync"   = synchronous flush()         (single === 0,         batching = TRUE)
\*   "flush1" = single-host flushRender(e1) (single === e1,        batching = FALSE)
BatchingFor(st) == IF Len(st) = 0 THEN FALSE ELSE st[Len(st)] # "flush1"

\* Two render targets: e1, e2 (pend[i] = 0 if not pending, else 1-based index in 3-slot queue)
Init ==
  /\ sched = [scheduled |-> FALSE, batching |-> FALSE, cursor |-> 0, qLen |-> 0,
              q1 |-> 0, q2 |-> 0, q3 |-> 0, stack |-> << >>]
  /\ pend = [e1 |-> 0, e2 |-> 0, dirty1 |-> FALSE, dirty2 |-> FALSE, active1 |-> FALSE]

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

\* Synchronous single-host flushRender(e1) (render-scheduler.ts:51, 79-85)
\* Clears e1's queue slot immediately while keeping pend.e1 non-zero until FinishFlush1.
StartFlush1 ==
  /\ pend.dirty1 /\ ~pend.active1 /\ Len(sched.stack) < MaxDepth
  /\ LET idx == pend.e1
         nst == Append(sched.stack, "flush1") IN
     /\ pend' = [pend EXCEPT !.active1 = TRUE]
     /\ sched' = [sched EXCEPT !.q1 = IF idx = 1 THEN 0 ELSE sched.q1,
                               !.q2 = IF idx = 2 THEN 0 ELSE sched.q2,
                               !.q3 = IF idx = 3 THEN 0 ELSE sched.q3,
                               !.batching = FALSE,
                               !.stack = nst]

FinishFlush1(throws) ==
  /\ pend.active1 /\ Len(sched.stack) > 0 /\ sched.stack[Len(sched.stack)] = "flush1"
  /\ LET idx == pend.e1
         nq1 == IF idx = 1 THEN 0 ELSE sched.q1
         nq2 == IF idx = 2 THEN 0 ELSE sched.q2
         nq3 == IF idx = 3 THEN 0 ELSE sched.q3
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1)
         compact == (Len(nst) = 0 /\ sched.cursor = sched.qLen)
         needSched == (sched.cursor < sched.qLen) IN
     /\ pend' = [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE, !.active1 = FALSE]
     /\ sched' = [scheduled |-> IF needSched THEN TRUE ELSE sched.scheduled,
                  batching |-> BatchingFor(nst),
                  cursor |-> IF compact THEN 0 ELSE sched.cursor,
                  qLen |-> IF compact THEN 0 ELSE sched.qLen,
                  q1 |-> IF compact THEN 0 ELSE nq1,
                  q2 |-> IF compact THEN 0 ELSE nq2,
                  q3 |-> IF compact THEN 0 ELSE nq3,
                  stack |-> nst]

\* Start microtask drain() (only when JS call stack is empty)
StartMicrotaskDrain ==
  /\ sched.scheduled /\ Len(sched.stack) = 0
  /\ sched' = [sched EXCEPT !.stack = <<"micro">>, !.batching = TRUE]
  /\ UNCHANGED pend

\* Start full-queue synchronous flush() (top-level or re-entrant up to MaxDepth)
StartSyncFlush ==
  /\ sched.cursor < sched.qLen /\ Len(sched.stack) < MaxDepth
  /\ sched' = [sched EXCEPT !.stack = Append(sched.stack, "sync"), !.batching = TRUE]
  /\ UNCHANGED pend

\* Advance one slot in the current drain/flush loop (succeeds or throws)
StepDrain(throws) ==
  /\ Len(sched.stack) > 0 /\ sched.stack[Len(sched.stack)] \in {"micro", "sync"}
  /\ LET top == sched.stack[Len(sched.stack)]
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1) IN
     IF sched.cursor < sched.qLen THEN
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
         \* render() throws after finishRender(el); current frame exits via finally.
         LET baseSched == IF top = "micro" THEN FALSE ELSE sched.scheduled
             compact == (Len(nst) = 0 /\ nc = sched.qLen)
             nextSched == IF nc < sched.qLen THEN TRUE ELSE baseSched IN
         /\ pend' = IF el = 1
                      THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
                      ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE]
         /\ sched' = [scheduled |-> nextSched,
                      batching |-> BatchingFor(nst),
                      cursor |-> IF compact THEN 0 ELSE nc,
                      qLen |-> IF compact THEN 0 ELSE sched.qLen,
                      q1 |-> IF compact THEN 0 ELSE nq1,
                      q2 |-> IF compact THEN 0 ELSE nq2,
                      q3 |-> IF compact THEN 0 ELSE nq3,
                      stack |-> nst]
       ELSE
         /\ pend' = IF el = 1
                      THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
                      ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE]
         /\ sched' = [sched EXCEPT !.cursor = nc, !.q1 = nq1, !.q2 = nq2, !.q3 = nq3]
     ELSE
       \* Loop finished -> exit current frame; only outermost frame (Len(nst) = 0) compacts queue
       LET nextSched == IF top = "micro" THEN FALSE ELSE sched.scheduled
           compact == (Len(nst) = 0 /\ sched.cursor = sched.qLen) IN
       /\ sched' = [scheduled |-> nextSched,
                    batching |-> BatchingFor(nst),
                    cursor |-> IF compact THEN 0 ELSE sched.cursor,
                    qLen |-> IF compact THEN 0 ELSE sched.qLen,
                    q1 |-> IF compact THEN 0 ELSE sched.q1,
                    q2 |-> IF compact THEN 0 ELSE sched.q2,
                    q3 |-> IF compact THEN 0 ELSE sched.q3,
                    stack |-> nst]
       /\ UNCHANGED pend

Next ==
  \/ Enqueue1
  \/ Enqueue2
  \/ StartFlush1
  \/ \E t \in BOOLEAN : FinishFlush1(t)
  \/ StartMicrotaskDrain
  \/ StartSyncFlush
  \/ \E t \in BOOLEAN : StepDrain(t)

\* Every dirty element is guaranteed to be scheduled or currently inside a flush/drain
DirtyImpliesScheduled == (pend.dirty1 \/ pend.dirty2) => (sched.scheduled \/ Len(sched.stack) > 0)
\* When idle (no microtask scheduled and no active frame), queue is compacted and nothing is pending
IdleImpliesCompacted ==
  (~sched.scheduled /\ Len(sched.stack) = 0) =>
    (sched.qLen = 0 /\ sched.cursor = 0 /\ pend.e1 = 0 /\ pend.e2 = 0 /\ ~pend.active1)
\* No duplicate live element across any pair of queue slots
NoDuplicateSlots ==
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q2)
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q3)
  /\ ~(sched.q2 # 0 /\ sched.q2 = sched.q3)
\* Re-entrant nesting depth never exceeds MaxDepth
DepthBounded == Len(sched.stack) <= MaxDepth
\* An active single-host flush never leaves its own slot live in the queue
ActiveSlotCleared ==
  pend.active1 => (sched.q1 # 1 /\ sched.q2 # 1 /\ sched.q3 # 1)
====
