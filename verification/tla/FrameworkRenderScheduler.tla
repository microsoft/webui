---- MODULE FrameworkRenderScheduler ----
EXTENDS Naturals, Sequences, FiniteSets
\* Traceable to:
\* - packages/webui-framework/src/render-scheduler.ts:21-106

VARIABLES sched, pend

\* Bounded re-entrant nesting depth (implementation caps at 32; 2 exercises nested
\* entry/exit, active-slot ownership, and depth-cap deferral exhaustively).
MaxDepth == 2

\* Stack frames matching the JS call stack of drain() (Len(stack) = flushing):
\*   kind   = "micro"  (single === undefined, batching = TRUE)
\*          | "sync"   (single === 0,         batching = TRUE)
\*          | "flush1" (single === e1,        batching = FALSE)
\*   active = 0 (between targets) | 1 (rendering e1) | 2 (rendering e2)
BatchingFor(st) == IF Len(st) = 0 THEN FALSE ELSE st[Len(st)].kind # "flush1"
SlotAt(s, idx) == IF idx = 1 THEN s.q1 ELSE IF idx = 2 THEN s.q2 ELSE IF idx = 3 THEN s.q3 ELSE 0
IsActive(st, t) == \E i \in 1..Len(st) : st[i].active = t
ActiveCount(st, t) == Cardinality({i \in 1..Len(st) : st[i].active = t})
CanEnterSync(st) == IF Len(st) = 0 THEN TRUE ELSE st[Len(st)].active # 0

\* Two render targets: e1, e2 (pend[i] = 0 if not pending, else 1-based index in 3-slot queue)
Init ==
  /\ sched = [scheduled |-> FALSE, batching |-> FALSE, cursor |-> 0, qLen |-> 0,
              q1 |-> 0, q2 |-> 0, q3 |-> 0, stack |-> << >>]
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

\* Synchronous single-host flushRender(e1) (render-scheduler.ts:51, 81-87)
\* Allowed at top level or re-entrantly while another target is mid-render.
\* If e1 is already active (pend.e1 > 0 and its queue slot is cleared), skips re-entry.
StartFlush1 ==
  /\ pend.dirty1 /\ Len(sched.stack) < MaxDepth /\ CanEnterSync(sched.stack)
  /\ LET idx == pend.e1 IN
     IF idx > 0 /\ SlotAt(sched, idx) # 1 THEN
       /\ UNCHANGED <<sched, pend>>
     ELSE
       LET nst == Append(sched.stack, [kind |-> "flush1", active |-> 1]) IN
       /\ sched' = [sched EXCEPT !.q1 = IF idx = 1 THEN 0 ELSE sched.q1,
                                 !.q2 = IF idx = 2 THEN 0 ELSE sched.q2,
                                 !.q3 = IF idx = 3 THEN 0 ELSE sched.q3,
                                 !.batching = FALSE,
                                 !.stack = nst]
       /\ UNCHANGED pend

FinishFlush1(throws) ==
  /\ Len(sched.stack) > 0 /\ sched.stack[Len(sched.stack)].kind = "flush1"
  /\ LET idx == pend.e1
         nq1 == IF idx = 1 THEN 0 ELSE sched.q1
         nq2 == IF idx = 2 THEN 0 ELSE sched.q2
         nq3 == IF idx = 3 THEN 0 ELSE sched.q3
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1)
         compact == (Len(nst) = 0 /\ sched.cursor = sched.qLen)
         needSched == (sched.cursor < sched.qLen) IN
     /\ pend' = [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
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
  /\ sched' = [sched EXCEPT !.stack = <<[kind |-> "micro", active |-> 0]>>, !.batching = TRUE]
  /\ UNCHANGED pend

\* Start full-queue synchronous flush() (top-level or re-entrant while mid-render up to MaxDepth)
StartSyncFlush ==
  /\ sched.cursor < sched.qLen /\ Len(sched.stack) < MaxDepth /\ CanEnterSync(sched.stack)
  /\ sched' = [sched EXCEPT !.stack = Append(sched.stack, [kind |-> "sync", active |-> 0]),
                            !.batching = TRUE]
  /\ UNCHANGED pend

\* Begin the next queued render in the active drain/flush loop (or exit loop when empty)
StartQueuedRender ==
  /\ Len(sched.stack) > 0
  /\ sched.stack[Len(sched.stack)].kind \in {"micro", "sync"}
  /\ sched.stack[Len(sched.stack)].active = 0
  /\ LET top == sched.stack[Len(sched.stack)]
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1) IN
     IF sched.cursor < sched.qLen THEN
       LET pos == sched.cursor + 1
           el == SlotAt(sched, pos)
           nq1 == IF pos = 1 THEN 0 ELSE sched.q1
           nq2 == IF pos = 2 THEN 0 ELSE sched.q2
           nq3 == IF pos = 3 THEN 0 ELSE sched.q3
           nc == sched.cursor + 1 IN
       IF el = 0 THEN
         /\ sched' = [sched EXCEPT !.cursor = nc]
         /\ UNCHANGED pend
       ELSE
         /\ sched' = [sched EXCEPT !.cursor = nc, !.q1 = nq1, !.q2 = nq2, !.q3 = nq3,
                                   !.stack = Append(nst, [kind |-> top.kind, active |-> el])]
         /\ UNCHANGED pend
     ELSE
       \* Loop finished -> exit current frame; only outermost frame (Len(nst) = 0) compacts queue
       LET nextSched == IF top.kind = "micro" THEN FALSE ELSE sched.scheduled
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

\* Complete the currently executing queued target (succeeds or throws out of current drain frame)
FinishQueuedRender(throws) ==
  /\ Len(sched.stack) > 0
  /\ sched.stack[Len(sched.stack)].kind \in {"micro", "sync"}
  /\ sched.stack[Len(sched.stack)].active \in {1, 2}
  /\ LET top == sched.stack[Len(sched.stack)]
         el == top.active
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1)
         npend == IF el = 1
                    THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
                    ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE] IN
     IF throws THEN
       LET baseSched == IF top.kind = "micro" THEN FALSE ELSE sched.scheduled
           compact == (Len(nst) = 0 /\ sched.cursor = sched.qLen)
           nextSched == IF sched.cursor < sched.qLen THEN TRUE ELSE baseSched IN
       /\ pend' = npend
       /\ sched' = [scheduled |-> nextSched,
                    batching |-> BatchingFor(nst),
                    cursor |-> IF compact THEN 0 ELSE sched.cursor,
                    qLen |-> IF compact THEN 0 ELSE sched.qLen,
                    q1 |-> IF compact THEN 0 ELSE sched.q1,
                    q2 |-> IF compact THEN 0 ELSE sched.q2,
                    q3 |-> IF compact THEN 0 ELSE sched.q3,
                    stack |-> nst]
     ELSE
       /\ pend' = npend
       /\ sched' = [sched EXCEPT !.stack = Append(nst, [kind |-> top.kind, active |-> 0])]

Next ==
  \/ Enqueue1
  \/ Enqueue2
  \/ StartFlush1
  \/ \E t \in BOOLEAN : FinishFlush1(t)
  \/ StartMicrotaskDrain
  \/ StartSyncFlush
  \/ StartQueuedRender
  \/ \E t \in BOOLEAN : FinishQueuedRender(t)

\* Every dirty element is guaranteed to be scheduled or currently inside a flush/drain
DirtyImpliesScheduled == (pend.dirty1 \/ pend.dirty2) => (sched.scheduled \/ Len(sched.stack) > 0)
\* When idle (no microtask scheduled and no active frame), queue is compacted and nothing is pending
IdleImpliesCompacted ==
  (~sched.scheduled /\ Len(sched.stack) = 0) =>
    (sched.qLen = 0 /\ sched.cursor = 0 /\ pend.e1 = 0 /\ pend.e2 = 0)
\* No duplicate live element across any pair of queue slots
NoDuplicateSlots ==
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q2)
  /\ ~(sched.q1 # 0 /\ sched.q1 = sched.q3)
  /\ ~(sched.q2 # 0 /\ sched.q2 = sched.q3)
\* Re-entrant nesting depth never exceeds MaxDepth
DepthBounded == Len(sched.stack) <= MaxDepth
\* Any currently executing target never has its own queue slot left live
ActiveSlotCleared ==
  /\ (IsActive(sched.stack, 1) => (sched.q1 # 1 /\ sched.q2 # 1 /\ sched.q3 # 1))
  /\ (IsActive(sched.stack, 2) => (sched.q1 # 2 /\ sched.q2 # 2 /\ sched.q3 # 2))
\* No target is ever concurrently entered in two nested frames (re-entrant flush or flushRender)
NoActiveReentrantRender ==
  /\ ActiveCount(sched.stack, 1) <= 1
  /\ ActiveCount(sched.stack, 2) <= 1
====
