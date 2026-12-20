---- MODULE FrameworkHydrationCompletion ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-framework/src/hydration-completion.ts:144-169, 340-410, 465-555

VARIABLES el, cnt, w1, w2

\* el: connected, ready, failed
\* cnt: activeWaiterCount, deliveryCount, tokenCount, lazyListener
\* w1 (p=1 tracked waiter), w2 (fast-path p=0 when ready, or p=1 when not ready): st (0=pend,1=queued,2=done), reg (bool), p (0|1)
Init ==
  /\ el = [connected |-> TRUE, ready |-> FALSE, failed |-> FALSE]
  /\ cnt = [active |-> 0, delivery |-> 0, token |-> 0, lazyListener |-> FALSE]
  /\ w1 = [reg |-> FALSE, st |-> 2, p |-> 0]
  /\ w2 = [reg |-> FALSE, st |-> 2, p |-> 0]

RegisterW1 ==
  /\ ~w1.reg /\ el.connected /\ ~el.failed
  /\ IF el.ready THEN
       /\ w1' = [reg |-> TRUE, st |-> 1, p |-> 0]
       /\ cnt' = [cnt EXCEPT !.delivery = cnt.delivery + 1]
     ELSE
       /\ w1' = [reg |-> TRUE, st |-> 0, p |-> 1]
       /\ cnt' = [cnt EXCEPT !.active = cnt.active + 1, !.token = cnt.token + 1, !.lazyListener = TRUE]
  /\ UNCHANGED <<el, w2>>

RegisterW2 ==
  /\ ~w2.reg /\ el.connected /\ ~el.failed
  /\ IF el.ready THEN
       /\ w2' = [reg |-> TRUE, st |-> 1, p |-> 0]
       /\ cnt' = [cnt EXCEPT !.delivery = cnt.delivery + 1]
     ELSE
       /\ w2' = [reg |-> TRUE, st |-> 0, p |-> 1]
       /\ cnt' = [cnt EXCEPT !.active = cnt.active + 1, !.token = cnt.token + 1, !.lazyListener = TRUE]
  /\ UNCHANGED <<el, w1>>

\* Element becomes ready -> settleIfReady -> settlePending(el, 1)
BecomeReady ==
  /\ el.connected /\ ~el.ready /\ ~el.failed
  /\ el' = [el EXCEPT !.ready = TRUE]
  /\ w1' = IF w1.reg /\ w1.st = 0 THEN [w1 EXCEPT !.st = 1] ELSE w1
  /\ w2' = IF w2.reg /\ w2.st = 0 THEN [w2 EXCEPT !.st = 1] ELSE w2
  /\ UNCHANGED cnt

DeliverW1 ==
  /\ w1.reg /\ w1.st = 1
  /\ w1' = [reg |-> FALSE, st |-> 2, p |-> 0]
  /\ IF w1.p = 1 THEN
       LET na == cnt.active - 1 IN
       cnt' = [cnt EXCEPT !.active = na, !.token = cnt.token - 1, !.lazyListener = (na > 0)]
     ELSE
       cnt' = [cnt EXCEPT !.delivery = cnt.delivery - 1]
  /\ UNCHANGED <<el, w2>>

DeliverW2 ==
  /\ w2.reg /\ w2.st = 1
  /\ w2' = [reg |-> FALSE, st |-> 2, p |-> 0]
  /\ IF w2.p = 1 THEN
       LET na == cnt.active - 1 IN
       cnt' = [cnt EXCEPT !.active = na, !.token = cnt.token - 1, !.lazyListener = (na > 0)]
     ELSE
       cnt' = [cnt EXCEPT !.delivery = cnt.delivery - 1]
  /\ UNCHANGED <<el, w1>>

\* Disconnect or Fail -> settlePending(el, 0 or 2): cancels BOTH st=0 and st=1!
CancelOrFail(isFail) ==
  /\ el.connected
  /\ el' = IF isFail THEN [el EXCEPT !.failed = TRUE] ELSE [el EXCEPT !.connected = FALSE]
  /\ LET dropA == (IF w1.reg /\ w1.p = 1 THEN 1 ELSE 0) + (IF w2.reg /\ w2.p = 1 THEN 1 ELSE 0)
         dropD == (IF w1.reg /\ w1.p = 0 THEN 1 ELSE 0) + (IF w2.reg /\ w2.p = 0 THEN 1 ELSE 0)
         na == cnt.active - dropA IN
     /\ cnt' = [active |-> na, delivery |-> cnt.delivery - dropD, token |-> cnt.token - dropA, lazyListener |-> (na > 0)]
     /\ w1' = IF w1.reg THEN [reg |-> FALSE, st |-> 2, p |-> 0] ELSE w1
     /\ w2' = IF w2.reg THEN [reg |-> FALSE, st |-> 2, p |-> 0] ELSE w2

Next ==
  \/ RegisterW1 \/ RegisterW2 \/ BecomeReady
  \/ DeliverW1 \/ DeliverW2
  \/ \E f \in BOOLEAN : CancelOrFail(f)

CountsExact ==
  /\ cnt.active = (IF w1.reg /\ w1.p = 1 THEN 1 ELSE 0) + (IF w2.reg /\ w2.p = 1 THEN 1 ELSE 0)
  /\ cnt.token = cnt.active
  /\ cnt.delivery = (IF w1.reg /\ w1.p = 0 THEN 1 ELSE 0) + (IF w2.reg /\ w2.p = 0 THEN 1 ELSE 0)
  /\ cnt.lazyListener <=> (cnt.active > 0)
====
