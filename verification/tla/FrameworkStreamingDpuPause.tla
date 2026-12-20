---- MODULE FrameworkStreamingDpuPause ----
EXTENDS Naturals, FiniteSets
\* Traceable to:
\* - packages/webui-framework/src/streaming-coordinator.ts:96-215, 290-325, 459-470
\* - packages/webui-framework/src/streaming-install.ts:24-56

VARIABLES coord, dpu, seqs, wire

\* Wire order: seq 0 arrives -> <template for="wb0"> (seq 1) arrives -> terminal (seq 2) arrives -> DOMContentLoaded.
\* Async interleavings: DrainStep and FallbackLoaded can occur at any point relative to wire events!
Init ==
  /\ coord = [nextSeq |-> 0, dpuPaused |-> 0, pumpScheduled |-> FALSE, parserDone |-> FALSE, halted |-> FALSE, terminalDone |-> FALSE]
  /\ dpu = "idle"
  /\ seqs = [q |-> {}, r |-> {}]
  /\ wire = [s0 |-> FALSE, patch |-> FALSE, term |-> FALSE]

ArriveSeq0 ==
  /\ ~wire.s0 /\ ~coord.halted
  /\ wire' = [wire EXCEPT !.s0 = TRUE]
  /\ IF coord.dpuPaused > 0 \/ seqs.r # {} THEN
       seqs' = [seqs EXCEPT !.r = seqs.r \cup {0}]
     ELSE
       seqs' = [seqs EXCEPT !.q = seqs.q \cup {0}]
  /\ coord' = [coord EXCEPT !.pumpScheduled = coord.pumpScheduled \/ (coord.dpuPaused < 2)]
  /\ UNCHANGED dpu

DetectDpuPatch ==
  /\ wire.s0 /\ ~wire.patch /\ ~coord.halted /\ dpu = "idle"
  /\ wire' = [wire EXCEPT !.patch = TRUE]
  /\ dpu' = "loading"
  /\ coord' = [coord EXCEPT !.dpuPaused = IF coord.dpuPaused = 0 THEN 1 ELSE coord.dpuPaused]
  /\ UNCHANGED seqs

ArriveTerminal ==
  /\ wire.patch /\ ~wire.term /\ ~coord.halted
  /\ wire' = [wire EXCEPT !.term = TRUE]
  /\ IF coord.dpuPaused > 0 \/ seqs.r # {} THEN
       seqs' = [seqs EXCEPT !.r = seqs.r \cup {2}]
     ELSE
       seqs' = [seqs EXCEPT !.q = seqs.q \cup {2}]
  /\ coord' = [coord EXCEPT !.pumpScheduled = coord.pumpScheduled \/ (coord.dpuPaused < 2)]
  /\ UNCHANGED dpu

DomContentLoaded ==
  /\ wire.term /\ ~coord.parserDone
  /\ LET canCheck == coord.dpuPaused = 0 /\ ~coord.pumpScheduled /\ seqs.q = {} /\ seqs.r = {} IN
     coord' = [coord EXCEPT !.parserDone = TRUE,
                            !.halted = coord.halted \/ (canCheck /\ ~coord.terminalDone)]
  /\ UNCHANGED <<dpu, seqs, wire>>

FallbackLoaded ==
  /\ dpu = "loading" /\ ~coord.halted /\ ~coord.terminalDone
  /\ dpu' = "installed"
  /\ LET allPending == seqs.q \cup seqs.r \cup {1} IN
     /\ seqs' = [q |-> allPending, r |-> {}]
     /\ coord' = [coord EXCEPT !.dpuPaused = 0,
                               !.pumpScheduled = coord.pumpScheduled \/ (allPending # {} \/ coord.parserDone)]
  /\ UNCHANGED wire

DrainStep ==
  /\ coord.pumpScheduled /\ ~coord.halted
  /\ IF coord.dpuPaused > 0 THEN
       /\ coord' = [coord EXCEPT !.dpuPaused = 2, !.pumpScheduled = FALSE]
       /\ UNCHANGED <<dpu, seqs, wire>>
     ELSE IF coord.nextSeq \in seqs.q THEN
       LET s == coord.nextSeq
           remQ == seqs.q \ {s}
           isTerm == (s = 2)
           doneDrain == (remQ = {} /\ seqs.r = {})
           truncFail == doneDrain /\ coord.parserDone /\ ~(coord.terminalDone \/ isTerm) IN
       /\ seqs' = [seqs EXCEPT !.q = remQ]
       /\ coord' = [coord EXCEPT !.nextSeq = s + 1,
                                 !.terminalDone = coord.terminalDone \/ isTerm,
                                 !.pumpScheduled = ~doneDrain,
                                 !.halted = coord.halted \/ truncFail]
       /\ UNCHANGED <<dpu, wire>>
     ELSE
       /\ LET failMismatch == seqs.q # {}
              truncFail == seqs.q = {} /\ seqs.r = {} /\ coord.parserDone /\ ~coord.terminalDone IN
          coord' = [coord EXCEPT !.pumpScheduled = FALSE,
                                 !.halted = coord.halted \/ failMismatch \/ truncFail]
       /\ UNCHANGED <<dpu, seqs, wire>>

Next ==
  \/ ArriveSeq0 \/ DetectDpuPatch \/ ArriveTerminal
  \/ DomContentLoaded \/ FallbackLoaded \/ DrainStep

NeverFalselyHalts == ~coord.halted
====
