---- MODULE FrameworkRenderScheduler ----
EXTENDS Naturals, Sequences, FiniteSets
\* Traceable to:
\* - packages/webui-framework/src/render-scheduler.ts:21-106
\* - packages/webui-framework/src/template-element.ts:1310-1356

VARIABLES sched, pend

\* Bounded re-entrant nesting depth (implementation caps at 32; 2 exercises nested
\* entry/exit, active-slot ownership, batch detachment, and depth-cap deferral).
MaxDepth == 2
\* 3 slots for fresh enqueues + 1 reserve slot so throw-time replay never blocks.
MaxFreshQ == 3
MaxQ == 4
EmptyQ == <<0, 0, 0, 0>>

\* Stack frames matching the JS call stack of drain() (Len(stack) = flushing):
\*   kind   = "micro"  (single === undefined, batching = TRUE)
\*          | "sync"   (single === 0,         batching = TRUE)
\*          | "flush1" (single === e1,        batching = FALSE)
\*   active = 0 (between targets) | 1 (rendering e1) | 2 (rendering e2)
BatchingFor(st) == IF Len(st) = 0 THEN FALSE ELSE st[Len(st)].kind # "flush1"
SlotAt(q, idx) == IF idx >= 1 /\ idx <= MaxQ THEN q[idx] ELSE 0
ClearSlot(q, idx) == IF idx >= 1 /\ idx <= MaxQ THEN [q EXCEPT ![idx] = 0] ELSE q
IsActive(st, t) == \E i \in 1..Len(st) : st[i].active = t
ActiveCount(st, t) == Cardinality({i \in 1..Len(st) : st[i].active = t})
CanEnterSync(st) == IF Len(st) = 0 THEN TRUE ELSE st[Len(st)].active # 0

\* Two render targets: e1, e2 (pend[i] = 0 if not pending, else 1-based queue index)
Init ==
  /\ sched = [scheduled |-> FALSE, batching |-> FALSE, cursor |-> 0, qLen |-> 0,
              q |-> EmptyQ, stack |-> << >>]
  /\ pend = [e1 |-> 0, e2 |-> 0, dirty1 |-> FALSE, dirty2 |-> FALSE]

\* Enqueue a dirty write to e1 (including while e1 is mid-render after batch detachment).
Enqueue1 ==
  /\ ~pend.dirty1
  /\ IF pend.e1 = 0 THEN
       /\ sched.qLen < MaxFreshQ
       /\ LET nl == sched.qLen + 1 IN
          /\ pend' = [pend EXCEPT !.e1 = nl, !.dirty1 = TRUE]
          /\ sched' = [sched EXCEPT !.qLen = nl,
                                    !.q = [sched.q EXCEPT ![nl] = 1],
                                    !.scheduled = TRUE]
     ELSE
       \* Target is already queued or active; mark dirty without duplicating its slot.
       /\ pend' = [pend EXCEPT !.dirty1 = TRUE]
       /\ UNCHANGED sched

\* Enqueue a dirty write to e2 (including while e2 is mid-render after batch detachment).
Enqueue2 ==
  /\ ~pend.dirty2
  /\ IF pend.e2 = 0 THEN
       /\ sched.qLen < MaxFreshQ
       /\ LET nl == sched.qLen + 1 IN
          /\ pend' = [pend EXCEPT !.e2 = nl, !.dirty2 = TRUE]
          /\ sched' = [sched EXCEPT !.qLen = nl,
                                    !.q = [sched.q EXCEPT ![nl] = 2],
                                    !.scheduled = TRUE]
     ELSE
       /\ pend' = [pend EXCEPT !.dirty2 = TRUE]
       /\ UNCHANGED sched

\* Synchronous single-host flushRender(e1) (render-scheduler.ts:51, 81-87)
\* If e1 is already active (pend.e1 > 0 and its slot is cleared), skips re-entry.
\* Otherwise clears e1's slot and detaches its dirty batch before executing.
StartFlush1 ==
  /\ pend.dirty1 /\ Len(sched.stack) < MaxDepth /\ CanEnterSync(sched.stack)
  /\ LET idx == pend.e1 IN
     IF idx > 0 /\ SlotAt(sched.q, idx) # 1 THEN
       /\ UNCHANGED <<sched, pend>>
     ELSE
       LET nst == Append(sched.stack, [kind |-> "flush1", active |-> 1]) IN
       /\ pend' = [pend EXCEPT !.dirty1 = FALSE]
       /\ sched' = [sched EXCEPT !.q = ClearSlot(sched.q, idx),
                                 !.batching = FALSE,
                                 !.stack = nst]

\* Complete flushRender(e1): on success, the render loop consumed any new dirty writes;
\* on throw, unprocessed tail or re-entrant writes (dirty1 \/ remain) re-enqueue e1
\* inside [RENDER]'s finally (template-element.ts:1351-1353) before drain()'s finally.
FinishFlush1(throws, remain) ==
  /\ Len(sched.stack) > 0 /\ sched.stack[Len(sched.stack)].kind = "flush1"
  /\ (~throws => ~remain)
  /\ LET idx == pend.e1
         qCleared == ClearSlot(sched.q, idx)
         requeue == throws /\ (pend.dirty1 \/ remain) /\ sched.qLen < MaxQ
         nqLen == IF requeue THEN sched.qLen + 1 ELSE sched.qLen
         nq == IF requeue THEN [qCleared EXCEPT ![nqLen] = 1] ELSE qCleared
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1)
         compact == (Len(nst) = 0 /\ sched.cursor = nqLen)
         needSched == (sched.cursor < nqLen) IN
     /\ (throws /\ (pend.dirty1 \/ remain)) => sched.qLen < MaxQ
     /\ pend' = IF requeue
                  THEN [pend EXCEPT !.e1 = nqLen, !.dirty1 = TRUE]
                  ELSE [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
     /\ sched' = [scheduled |-> IF needSched THEN TRUE ELSE sched.scheduled,
                  batching |-> BatchingFor(nst),
                  cursor |-> IF compact THEN 0 ELSE sched.cursor,
                  qLen |-> IF compact THEN 0 ELSE nqLen,
                  q |-> IF compact THEN EmptyQ ELSE nq,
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

\* Begin the next queued render: clears slot, advances cursor, and detaches target's
\* current dirty batch (template-element.ts:1325) so nested writes can arrive mid-render.
StartQueuedRender ==
  /\ Len(sched.stack) > 0
  /\ sched.stack[Len(sched.stack)].kind \in {"micro", "sync"}
  /\ sched.stack[Len(sched.stack)].active = 0
  /\ LET top == sched.stack[Len(sched.stack)]
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1) IN
     IF sched.cursor < sched.qLen THEN
       LET pos == sched.cursor + 1
           el == SlotAt(sched.q, pos)
           nq == ClearSlot(sched.q, pos)
           nc == sched.cursor + 1 IN
       IF el = 0 THEN
         /\ sched' = [sched EXCEPT !.cursor = nc]
         /\ UNCHANGED pend
       ELSE
         /\ pend' = IF el = 1
                      THEN [pend EXCEPT !.dirty1 = FALSE]
                      ELSE [pend EXCEPT !.dirty2 = FALSE]
         /\ sched' = [sched EXCEPT !.cursor = nc, !.q = nq,
                                   !.stack = Append(nst, [kind |-> top.kind, active |-> el])]
     ELSE
       \* Loop finished -> exit current frame; only outermost frame compacts queue
       LET nextSched == IF top.kind = "micro" THEN FALSE ELSE sched.scheduled
           compact == (Len(nst) = 0 /\ sched.cursor = sched.qLen) IN
       /\ sched' = [scheduled |-> nextSched,
                    batching |-> BatchingFor(nst),
                    cursor |-> IF compact THEN 0 ELSE sched.cursor,
                    qLen |-> IF compact THEN 0 ELSE sched.qLen,
                    q |-> IF compact THEN EmptyQ ELSE sched.q,
                    stack |-> nst]
       /\ UNCHANGED pend

\* Complete the active queued target: on success, the while(this.$dp) loop consumed any
\* writes that arrived mid-render; on throw, retained tail or re-entrant writes re-enqueue
\* the target before drain()'s finally unwinds the current frame.
FinishQueuedRender(throws, remain) ==
  /\ Len(sched.stack) > 0
  /\ sched.stack[Len(sched.stack)].kind \in {"micro", "sync"}
  /\ sched.stack[Len(sched.stack)].active \in {1, 2}
  /\ (~throws => ~remain)
  /\ LET top == sched.stack[Len(sched.stack)]
         el == top.active
         hasDirty == IF el = 1 THEN pend.dirty1 ELSE pend.dirty2
         requeue == throws /\ (hasDirty \/ remain) /\ sched.qLen < MaxQ
         nst == SubSeq(sched.stack, 1, Len(sched.stack) - 1) IN
     IF throws THEN
       /\ (hasDirty \/ remain) => sched.qLen < MaxQ
       /\ LET nqLen == IF requeue THEN sched.qLen + 1 ELSE sched.qLen
              nq == IF requeue THEN [sched.q EXCEPT ![nqLen] = el] ELSE sched.q
              baseSched == IF top.kind = "micro" THEN FALSE ELSE sched.scheduled
              compact == (Len(nst) = 0 /\ sched.cursor = nqLen)
              nextSched == IF sched.cursor < nqLen THEN TRUE ELSE baseSched IN
          /\ pend' = IF el = 1
                       THEN [pend EXCEPT !.e1 = IF requeue THEN nqLen ELSE 0, !.dirty1 = requeue]
                       ELSE [pend EXCEPT !.e2 = IF requeue THEN nqLen ELSE 0, !.dirty2 = requeue]
          /\ sched' = [scheduled |-> nextSched,
                       batching |-> BatchingFor(nst),
                       cursor |-> IF compact THEN 0 ELSE sched.cursor,
                       qLen |-> IF compact THEN 0 ELSE nqLen,
                       q |-> IF compact THEN EmptyQ ELSE nq,
                       stack |-> nst]
     ELSE
       /\ pend' = IF el = 1
                    THEN [pend EXCEPT !.e1 = 0, !.dirty1 = FALSE]
                    ELSE [pend EXCEPT !.e2 = 0, !.dirty2 = FALSE]
       /\ sched' = [sched EXCEPT !.stack = Append(nst, [kind |-> top.kind, active |-> 0])]

Next ==
  \/ Enqueue1
  \/ Enqueue2
  \/ StartFlush1
  \/ \E t \in BOOLEAN, r \in BOOLEAN : FinishFlush1(t, r)
  \/ StartMicrotaskDrain
  \/ StartSyncFlush
  \/ StartQueuedRender
  \/ \E t \in BOOLEAN, r \in BOOLEAN : FinishQueuedRender(t, r)

\* Every dirty element is guaranteed to be scheduled or currently inside a flush/drain
DirtyImpliesScheduled == (pend.dirty1 \/ pend.dirty2) => (sched.scheduled \/ Len(sched.stack) > 0)
\* When idle (no microtask scheduled and no active frame), queue is compacted and nothing is pending
IdleImpliesCompacted ==
  (~sched.scheduled /\ Len(sched.stack) = 0) =>
    (sched.qLen = 0 /\ sched.cursor = 0 /\ pend.e1 = 0 /\ pend.e2 = 0)
\* No duplicate live element across any pair of queue slots
NoDuplicateSlots ==
  \A i \in 1..MaxQ, j \in 1..MaxQ :
    (i < j /\ sched.q[i] # 0) => sched.q[i] # sched.q[j]
\* Re-entrant nesting depth never exceeds MaxDepth
DepthBounded == Len(sched.stack) <= MaxDepth
\* Any currently executing target never has its own queue slot left live
ActiveSlotCleared ==
  /\ (IsActive(sched.stack, 1) => \A i \in 1..MaxQ : sched.q[i] # 1)
  /\ (IsActive(sched.stack, 2) => \A i \in 1..MaxQ : sched.q[i] # 2)
\* No target is ever concurrently entered in two nested frames (re-entrant flush or flushRender)
NoActiveReentrantRender ==
  /\ ActiveCount(sched.stack, 1) <= 1
  /\ ActiveCount(sched.stack, 2) <= 1
====
