---- MODULE DeliveryInventoryEpoch ----
EXTENDS Naturals
\* Traceable to:
\* - packages/webui-delivery/src/inventory.ts:4-34
\* - packages/webui-delivery/src/router-core.ts:436-508, 767-802
\* - packages/webui-delivery/src/templates.ts:38-115

VARIABLES residentA, residentB, invA, invB, epoch, f1, f2

Init ==
  /\ residentA = TRUE
  /\ residentB = FALSE
  /\ invA = TRUE
  /\ invB = FALSE
  /\ epoch = 0
  /\ f1 = [phase |-> "idle", epoch |-> 0, hasA |-> FALSE, hasB |-> FALSE]
  /\ f2 = [phase |-> "idle", epoch |-> 0, hasA |-> FALSE, hasB |-> FALSE]

StartFetch1 ==
  /\ f1.phase = "idle"
  /\ f1' = [phase |-> "inflight", epoch |-> epoch, hasA |-> ~invA, hasB |-> ~invB]
  /\ UNCHANGED <<residentA, residentB, invA, invB, epoch, f2>>

StartFetch2 ==
  /\ f2.phase = "idle"
  /\ f2' = [phase |-> "inflight", epoch |-> epoch, hasA |-> ~invA, hasB |-> ~invB]
  /\ UNCHANGED <<residentA, residentB, invA, invB, epoch, f1>>

\* Step 1 of registerTemplatesAndStyles (templates.ts:89-93): writes templates BEFORE awaiting readiness
Fetch1WriteTemplates ==
  /\ f1.phase = "inflight"
  /\ residentA' = (residentA \/ f1.hasA)
  /\ residentB' = (residentB \/ f1.hasB)
  /\ f1' = [f1 EXCEPT !.phase = "readiness"]
  /\ UNCHANGED <<invA, invB, epoch, f2>>

\* Step 2 of registerTemplatesAndStyles (templates.ts:107-108): after readiness resolves, calls updateInventory(inv, epoch)
Fetch1AcceptInv ==
  /\ f1.phase = "readiness"
  /\ IF f1.epoch = epoch THEN
       /\ invA' = (invA \/ f1.hasA)
       /\ invB' = (invB \/ f1.hasB)
     ELSE
       UNCHANGED <<invA, invB>>
  /\ f1' = [f1 EXCEPT !.phase = "idle"]
  /\ UNCHANGED <<residentA, residentB, epoch, f2>>

Fetch2WriteTemplates ==
  /\ f2.phase = "inflight"
  /\ residentA' = (residentA \/ f2.hasA)
  /\ residentB' = (residentB \/ f2.hasB)
  /\ f2' = [f2 EXCEPT !.phase = "readiness"]
  /\ UNCHANGED <<invA, invB, epoch, f1>>

Fetch2AcceptInv ==
  /\ f2.phase = "readiness"
  /\ IF f2.epoch = epoch THEN
       /\ invA' = (invA \/ f2.hasA)
       /\ invB' = (invB \/ f2.hasB)
     ELSE
       UNCHANGED <<invA, invB>>
  /\ f2' = [f2 EXCEPT !.phase = "idle"]
  /\ UNCHANGED <<residentA, residentB, epoch, f1>>

RouterGc ==
  /\ epoch < 3
  /\ residentA' = FALSE
  /\ residentB' = FALSE
  /\ invA' = FALSE
  /\ invB' = FALSE
  /\ epoch' = epoch + 1
  /\ UNCHANGED <<f1, f2>>

Next ==
  \/ StartFetch1 \/ Fetch1WriteTemplates \/ Fetch1AcceptInv
  \/ StartFetch2 \/ Fetch2WriteTemplates \/ Fetch2AcceptInv
  \/ RouterGc

\* Inventory bit must NEVER claim a template is present if it is not actually resident!
InventorySubsetOfResident ==
  (invA => residentA) /\ (invB => residentB)
====
