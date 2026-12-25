---- MODULE DeliveryCacheAccounting ----
EXTENDS Naturals, FiniteSets
\* Traceable to:
\* - packages/webui-delivery/src/cache.ts:104-280

CONSTANTS MaxEntries, MaxBytes

VARIABLES entries, tagIndex, totalBytes

Paths == {"p1", "p2", "p3"}
Tags == {"t1", "t2"}
Sizes == {1, 2, 3}

Init ==
  /\ entries = [p \in Paths |-> [present |-> FALSE, bytes |-> 0, tags |-> {}]]
  /\ tagIndex = [t \in Tags |-> {}]
  /\ totalBytes = 0

CountPresent(e) == Cardinality({p \in Paths : e[p].present})

SumBytes(e) ==
  (IF e["p1"].present THEN e["p1"].bytes ELSE 0) +
  (IF e["p2"].present THEN e["p2"].bytes ELSE 0) +
  (IF e["p3"].present THEN e["p3"].bytes ELSE 0)

EvictPath(e, ti, tb, p) ==
  IF ~e[p].present THEN [e |-> e, ti |-> ti, tb |-> tb]
  ELSE
    [ e  |-> [e EXCEPT ![p] = [present |-> FALSE, bytes |-> 0, tags |-> {}]],
      ti |-> [t \in Tags |-> ti[t] \ {p}],
      tb |-> tb - e[p].bytes ]

SumRemoved(e, vset) ==
  (IF "p1" \in vset /\ e["p1"].present THEN e["p1"].bytes ELSE 0) +
  (IF "p2" \in vset /\ e["p2"].present THEN e["p2"].bytes ELSE 0) +
  (IF "p3" \in vset /\ e["p3"].present THEN e["p3"].bytes ELSE 0)

EvictSet(e, ti, tb, vset) ==
  LET newE == [q \in Paths |-> IF q \in vset THEN [present |-> FALSE, bytes |-> 0, tags |-> {}] ELSE e[q]] IN
  [ e  |-> newE,
    ti |-> [t \in Tags |-> ti[t] \ vset],
    tb |-> tb - SumRemoved(e, vset) ]

Store(p, sz, tset) ==
  /\ sz <= MaxBytes
  /\ LET afterOld == EvictPath(entries, tagIndex, totalBytes, p) IN
     \* If still over capacity after evicting old p, evict any sufficient subset of present entries
     \* (abstracting cache.ts's multi-victim LRU eviction loop).
     IF CountPresent(afterOld.e) < MaxEntries /\ afterOld.tb + sz <= MaxBytes THEN
       /\ entries' = [afterOld.e EXCEPT ![p] = [present |-> TRUE, bytes |-> sz, tags |-> tset]]
       /\ tagIndex' = [t \in Tags |-> IF t \in tset THEN afterOld.ti[t] \cup {p} ELSE afterOld.ti[t]]
       /\ totalBytes' = afterOld.tb + sz
     ELSE
       \E victims \in SUBSET {q \in Paths : afterOld.e[q].present} :
         /\ victims /= {}
         /\ LET afterV == EvictSet(afterOld.e, afterOld.ti, afterOld.tb, victims) IN
            /\ CountPresent(afterV.e) < MaxEntries
            /\ afterV.tb + sz <= MaxBytes
            /\ entries' = [afterV.e EXCEPT ![p] = [present |-> TRUE, bytes |-> sz, tags |-> tset]]
            /\ tagIndex' = [t \in Tags |-> IF t \in tset THEN afterV.ti[t] \cup {p} ELSE afterV.ti[t]]
            /\ totalBytes' = afterV.tb + sz

InvalidateTag(tag) ==
  /\ LET toEvict == tagIndex[tag] IN
     /\ entries' = [p \in Paths |-> IF p \in toEvict THEN [present |-> FALSE, bytes |-> 0, tags |-> {}] ELSE entries[p]]
     /\ tagIndex' = [t \in Tags |-> tagIndex[t] \ toEvict]
     /\ totalBytes' = totalBytes - SumRemoved(entries, toEvict)

ClearAll ==
  /\ entries' = [p \in Paths |-> [present |-> FALSE, bytes |-> 0, tags |-> {}]]
  /\ tagIndex' = [t \in Tags |-> {}]
  /\ totalBytes' = 0

Next ==
  \/ \E p \in Paths, sz \in Sizes, tset \in SUBSET Tags : Store(p, sz, tset)
  \/ \E t \in Tags : InvalidateTag(t)
  \/ ClearAll

BytesExactSum == totalBytes = SumBytes(entries)
BytesWithinMax == totalBytes <= MaxBytes
EntriesWithinMax == CountPresent(entries) <= MaxEntries
TagIndexExact ==
  \A t \in Tags, p \in Paths : (p \in tagIndex[t]) <=> (entries[p].present /\ t \in entries[p].tags)
====
