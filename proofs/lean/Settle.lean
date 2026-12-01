/-
`settle` brings every balance to 0.

The Rust side (`settle_rules` in crates/axiom-parser/src/simple.rs) has Z3 check
each transfer's range and overflow for a fixed group size, and requires the
balances to sum to 0 (the `o.sum = 0` below). This file proves, for any number
of people, that the transfers it computes cancel every balance exactly.

Person i (0-based) owes `pos o[i]` or is owed `neg o[i]`. Debtors are laid out
on a line in list order (D k = what the first k people owe), creditors likewise
(C k). Person i sends person j the overlap of [D i, D (i+1)] and [C j, C (j+1)]:
`settle_N_(i+1)_(j+1)` computes exactly `ov` below.
-/

def pos (x : Int) : Int := max x 0
def neg (x : Int) : Int := max (-x) 0

/-- Sum of the first k widths. -/
def P (ws : List Int) (k : Nat) : Int := ((ws.take k)).sum

def D (o : List Int) (k : Nat) : Int := P (o.map pos) k
def C (o : List Int) (k : Nat) : Int := P (o.map neg) k

/-- Overlap of [a, b] and [c, d], or 0. -/
def ov (a b c d : Int) : Int := max 0 (min b d - max a c)

/-- What person i sends person j. -/
def t (o : List Int) (i j : Nat) : Int := ov (D o i) (D o (i + 1)) (C o j) (C o (j + 1))

def sent (o : List Int) (i : Nat) : Int := ((List.range o.length).map (t o i)).sum
def recv (o : List Int) (j : Nat) : Int := ((List.range o.length).map (fun i => t o i j)).sum

/-- Overlap of [a, b] with consecutive intervals of widths `ws` starting at s. -/
def cov (a b s : Int) : List Int → Int
  | [] => 0
  | w :: ws => ov a b s (s + w) + cov a b (s + w) ws

theorem cov_zero (a b : Int) : ∀ (ws : List Int) (s : Int), (∀ w ∈ ws, 0 ≤ w) → b ≤ s →
    cov a b s ws = 0
  | [], _, _, _ => rfl
  | w :: ws, s, hw, hb => by
    have h0 : 0 ≤ w := hw w (by simp)
    have := cov_zero a b ws (s + w) (fun x hx => hw x (by simp [hx])) (by omega)
    simp only [cov, ov, this]
    omega

theorem cov_shift (a b : Int) : ∀ (ws : List Int) (s : Int), (∀ w ∈ ws, 0 ≤ w) → a ≤ s →
    cov a b s ws = cov s b s ws
  | [], _, _, _ => rfl
  | w :: ws, s, hw, ha => by
    have h0 : 0 ≤ w := hw w (by simp)
    have hr : ∀ x ∈ ws, 0 ≤ x := fun x hx => hw x (by simp [hx])
    simp only [cov]
    rw [cov_shift a b ws (s + w) hr (by omega), cov_shift s b ws (s + w) hr (by omega)]
    simp only [ov]
    omega

/-- The intervals cover [a, b] exactly once. -/
theorem cov_eq : ∀ (ws : List Int) (s a b : Int), (∀ w ∈ ws, 0 ≤ w) → s ≤ a → a ≤ b →
    b ≤ s + ws.sum → cov a b s ws = b - a
  | [], _, _, _, _, _, _, hb => by simp at hb; simp [cov]; omega
  | w :: ws, s, a, b, hw, hs, hab, hb => by
    have h0 : 0 ≤ w := hw w (by simp)
    have hr : ∀ x ∈ ws, 0 ≤ x := fun x hx => hw x (by simp [hx])
    simp only [List.sum_cons] at hb
    simp only [cov]
    by_cases h1 : b ≤ s + w
    · rw [cov_zero a b ws (s + w) hr h1]; simp only [ov]; omega
    · by_cases h2 : s + w ≤ a
      · rw [cov_eq ws (s + w) a b hr h2 hab (by omega)]; simp only [ov]; omega
      · rw [cov_shift a b ws (s + w) hr (by omega),
            cov_eq ws (s + w) (s + w) b hr (by omega) (by omega) (by omega)]
        simp only [ov]; omega

/-- The sum over j as `settle` computes it is `cov`. -/
theorem range_cov : ∀ (ws : List Int) (s a b : Int),
    ((List.range ws.length).map (fun j => ov a b (s + P ws j) (s + P ws (j + 1)))).sum
      = cov a b s ws
  | [], _, _, _ => by simp [cov]
  | w :: ws, s, a, b => by
    rw [List.length_cons, List.range_succ_eq_map, List.map_cons, List.sum_cons, List.map_map]
    have := range_cov ws (s + w) a b
    simp only [cov, P, List.take_succ_cons, List.take_zero, List.sum_cons, List.sum_nil,
      Function.comp_def] at this ⊢
    rw [← this]
    congr 1
    · congr 1 <;> omega
    · congr 1; apply List.map_congr_left; intro j _
      simp only [Nat.succ_eq_add_one]; congr 1 <;> omega

theorem pos_nonneg (o : List Int) : ∀ w ∈ o.map pos, 0 ≤ w := by
  intro w hw; simp only [List.mem_map] at hw; obtain ⟨x, _, rfl⟩ := hw; simp [pos]; omega
theorem neg_nonneg (o : List Int) : ∀ w ∈ o.map neg, 0 ≤ w := by
  intro w hw; simp only [List.mem_map] at hw; obtain ⟨x, _, rfl⟩ := hw; simp [neg]; omega

theorem P_mono (ws : List Int) (h : ∀ w ∈ ws, 0 ≤ w) : ∀ k, P ws k ≤ P ws (k + 1) := by
  induction ws with
  | nil => intro k; simp [P]
  | cons w ws ih =>
    intro k
    have hr : ∀ x ∈ ws, 0 ≤ x := fun x hx => h x (by simp [hx])
    cases k with
    | zero => simp [P]; exact h w (by simp)
    | succ k => have := ih hr k; simp only [P, List.take_succ_cons, List.sum_cons] at this ⊢; omega

theorem P_le_sum (ws : List Int) (h : ∀ w ∈ ws, 0 ≤ w) : ∀ k, P ws k ≤ ws.sum := by
  induction ws with
  | nil => intro k; simp [P]
  | cons w ws ih =>
    intro k
    have hr : ∀ x ∈ ws, 0 ≤ x := fun x hx => h x (by simp [hx])
    have h0 := h w (by simp)
    cases k with
    | zero => simp [P]; have := ih hr 0; simp [P] at this; omega
    | succ k => have := ih hr k; simp only [P, List.take_succ_cons, List.sum_cons] at this ⊢; omega

theorem P_succ (ws : List Int) : ∀ (i : Nat) (hi : i < ws.length), P ws (i + 1) = P ws i + ws[i] := by
  induction ws with
  | nil => intro i hi; simp at hi
  | cons w ws ih =>
    intro i hi
    cases i with
    | zero => simp [P]
    | succ i =>
      have := ih i (by simp at hi; omega)
      simp only [P, List.take_succ_cons, List.sum_cons, List.getElem_cons_succ] at this ⊢; omega

theorem pos_sub_neg : ∀ o : List Int, (o.map pos).sum - (o.map neg).sum = o.sum
  | [] => by simp
  | x :: o => by have := pos_sub_neg o; simp only [List.map_cons, List.sum_cons, pos, neg] at this ⊢; omega

theorem P_nonneg (ws : List Int) (h : ∀ w ∈ ws, 0 ≤ w) : ∀ k, 0 ≤ P ws k := by
  intro k
  induction k with
  | zero => simp [P]
  | succ k ih => have := P_mono ws h k; omega

theorem ov_comm (a b c d : Int) : ov a b c d = ov c d a b := by simp only [ov]; omega

/-- What a person sends adds up to what they owe. -/
theorem sent_eq (o : List Int) (h : o.sum = 0) (i : Nat) (hi : i < o.length) :
    sent o i = pos o[i] := by
  have hd := P_succ (o.map pos) i (by simp; omega)
  have hlen : (o.map neg).length = o.length := by simp
  have hc := range_cov (o.map neg) 0 (D o i) (D o (i + 1))
  simp only [Int.zero_add, hlen] at hc
  have h1 := P_nonneg _ (pos_nonneg o) i
  have h2 := P_mono _ (pos_nonneg o) i
  have h3 := P_le_sum _ (pos_nonneg o) (i + 1)
  have h4 := pos_sub_neg o
  have e : sent o i = cov (D o i) (D o (i + 1)) 0 (o.map neg) := by
    rw [← hc]; rfl
  rw [e]; simp only [D]
  rw [cov_eq _ 0 _ _ (neg_nonneg o) h1 h2 (by omega)]
  simp at hd; omega

/-- What a person receives adds up to what they are owed. -/
theorem recv_eq (o : List Int) (h : o.sum = 0) (j : Nat) (hj : j < o.length) :
    recv o j = neg o[j] := by
  have hd := P_succ (o.map neg) j (by simp; omega)
  have hlen : (o.map pos).length = o.length := by simp
  have hc := range_cov (o.map pos) 0 (C o j) (C o (j + 1))
  simp only [Int.zero_add, hlen] at hc
  have h1 := P_nonneg _ (neg_nonneg o) j
  have h2 := P_mono _ (neg_nonneg o) j
  have h3 := P_le_sum _ (neg_nonneg o) (j + 1)
  have h4 := pos_sub_neg o
  have e : recv o j = cov (C o j) (C o (j + 1)) 0 (o.map pos) := by
    rw [← hc]; unfold recv t; congr 1; apply List.map_congr_left; intro i _; exact ov_comm _ _ _ _
  rw [e]; simp only [C]
  rw [cov_eq _ 0 _ _ (pos_nonneg o) h1 h2 (by omega)]
  simp at hd; omega

/-- After `settle`, every balance is 0. -/
theorem settle_all_zero (o : List Int) (h : o.sum = 0) (i : Nat) (hi : i < o.length) :
    o[i] - sent o i + recv o i = 0 := by
  rw [sent_eq o h i hi, recv_eq o h i hi]; simp only [pos, neg]; omega

/-! ## At most n - 1 transfers

`transfers o` counts the pairs `(i, j)` (encoded as `k = i * n + j`) whose
amount `t o i j` is positive. Each positive pair gets a rank
`rankD o i + rankC o j`: the debtors before `i` plus the creditors before `j`.
The rank is injective on positive pairs and below n - 1, so there are at most
n - 1 of them. -/

/-- Debtors (`0 < x`) among the first `k` balances. -/
def rankD : List Int → Nat → Nat
  | [], _ => 0
  | _ :: _, 0 => 0
  | x :: xs, k + 1 => (if 0 < x then 1 else 0) + rankD xs k

/-- Creditors (`x < 0`) among the first `k` balances. -/
def rankC : List Int → Nat → Nat
  | [], _ => 0
  | _ :: _, 0 => 0
  | x :: xs, k + 1 => (if x < 0 then 1 else 0) + rankC xs k

theorem rankD_zero (o : List Int) : rankD o 0 = 0 := by
  cases o <;> rfl

theorem rankC_zero (o : List Int) : rankC o 0 = 0 := by
  cases o <;> rfl

theorem rankD_succ : ∀ (o : List Int) (i : Nat) (hi : i < o.length),
    rankD o (i + 1) = rankD o i + (if 0 < o[i] then 1 else 0)
  | [], _, hi => by simp at hi
  | x :: xs, 0, _ => by simp [rankD, rankD_zero]
  | x :: xs, i + 1, hi => by
    have := rankD_succ xs i (by simp at hi; omega)
    simp only [rankD, List.getElem_cons_succ] at this ⊢
    omega

theorem rankC_succ : ∀ (o : List Int) (j : Nat) (hj : j < o.length),
    rankC o (j + 1) = rankC o j + (if o[j] < 0 then 1 else 0)
  | [], _, hj => by simp at hj
  | x :: xs, 0, _ => by simp [rankC, rankC_zero]
  | x :: xs, j + 1, hj => by
    have := rankC_succ xs j (by simp at hj; omega)
    simp only [rankC, List.getElem_cons_succ] at this ⊢
    omega

theorem rankD_mono_step : ∀ (o : List Int) (k : Nat), rankD o k ≤ rankD o (k + 1)
  | [], _ => by simp [rankD]
  | _ :: _, 0 => by simp [rankD, rankD_zero]
  | x :: xs, k + 1 => by
    have := rankD_mono_step xs k
    simp only [rankD]
    omega

theorem rankC_mono_step : ∀ (o : List Int) (k : Nat), rankC o k ≤ rankC o (k + 1)
  | [], _ => by simp [rankC]
  | _ :: _, 0 => by simp [rankC, rankC_zero]
  | x :: xs, k + 1 => by
    have := rankC_mono_step xs k
    simp only [rankC]
    omega

theorem rankD_le (o : List Int) {a b : Nat} (h : a ≤ b) : rankD o a ≤ rankD o b := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => exact Nat.le_trans ih (rankD_mono_step o _)

theorem rankC_le (o : List Int) {a b : Nat} (h : a ≤ b) : rankC o a ≤ rankC o b := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => exact Nat.le_trans ih (rankC_mono_step o _)

theorem rank_total : ∀ (o : List Int), rankD o o.length + rankC o o.length ≤ o.length
  | [] => by simp [rankD, rankC]
  | x :: xs => by
    have := rank_total xs
    have hx : (if 0 < x then 1 else 0) + (if x < 0 then 1 else 0) ≤ (1 : Nat) := by
      split <;> split <;> omega
    simp only [List.length_cons, rankD, rankC]
    omega

theorem P_le_of_le (ws : List Int) (h : ∀ w ∈ ws, 0 ≤ w) {a b : Nat} (hab : a ≤ b) :
    P ws a ≤ P ws b := by
  induction hab with
  | refl => exact Int.le_refl _
  | step _ ih => exact Int.le_trans ih (P_mono ws h _)

theorem D_le (o : List Int) {a b : Nat} (h : a ≤ b) : D o a ≤ D o b :=
  P_le_of_le _ (pos_nonneg o) h

theorem C_le (o : List Int) {a b : Nat} (h : a ≤ b) : C o a ≤ C o b :=
  P_le_of_le _ (neg_nonneg o) h

theorem D_succ (o : List Int) (i : Nat) (hi : i < o.length) :
    D o (i + 1) = D o i + pos o[i] := by
  have := P_succ (o.map pos) i (by simp; omega)
  simp only [List.getElem_map] at this
  exact this

theorem C_succ (o : List Int) (j : Nat) (hj : j < o.length) :
    C o (j + 1) = C o j + neg o[j] := by
  have := P_succ (o.map neg) j (by simp; omega)
  simp only [List.getElem_map] at this
  exact this

/-- A positive amount needs its debtor and creditor intervals to overlap. -/
theorem t_pos {o : List Int} {i j : Nat} (h : 0 < t o i j) :
    C o j < D o (i + 1) ∧ D o i < C o (j + 1) ∧ D o i < D o (i + 1) ∧ C o j < C o (j + 1) := by
  unfold t ov at h
  omega

theorem debtor_of_t {o : List Int} {i j : Nat} (hi : i < o.length) (h : 0 < t o i j) :
    0 < o[i] := by
  have hd := D_succ o i hi
  have := (t_pos h).2.2.1
  unfold pos at *
  omega

theorem creditor_of_t {o : List Int} {i j : Nat} (hj : j < o.length) (h : 0 < t o i j) :
    o[j] < 0 := by
  have hc := C_succ o j hj
  have := (t_pos h).2.2.2
  unfold neg at *
  omega

/-- Positive pairs go up in both coordinates together: a later debtor's
positive creditor is not an earlier one. -/
theorem chain_of_t {o : List Int} {i i' j j' : Nat} (h : 0 < t o i j) (h' : 0 < t o i' j')
    (hii : i < i') : j ≤ j' := by
  rcases Nat.lt_or_ge j' j with hlt | hge
  · exfalso
    have A := t_pos h
    have B := t_pos h'
    have m1 := C_le o (show j' + 1 ≤ j by omega)
    have m2 := D_le o (show i + 1 ≤ i' by omega)
    omega
  · exact hge

theorem rankD_gap {o : List Int} {i i' : Nat} (hi : i < o.length) (hp : 0 < o[i])
    (hii : i < i') : rankD o i + 1 ≤ rankD o i' := by
  have s := rankD_succ o i hi
  simp only [hp, ↓reduceIte] at s
  have := rankD_le o (show i + 1 ≤ i' by omega)
  omega

theorem rankC_gap {o : List Int} {j j' : Nat} (hj : j < o.length) (hn : o[j] < 0)
    (hjj : j < j') : rankC o j + 1 ≤ rankC o j' := by
  have s := rankC_succ o j hj
  simp only [hn, ↓reduceIte] at s
  have := rankC_le o (show j + 1 ≤ j' by omega)
  omega

/-- The rank of a positive pair is injective. -/
theorem rank_inj {o : List Int} {i i' j j' : Nat} (hi : i < o.length) (hi' : i' < o.length)
    (hj : j < o.length) (hj' : j' < o.length) (h : 0 < t o i j) (h' : 0 < t o i' j')
    (heq : rankD o i + rankC o j = rankD o i' + rankC o j') : i = i' ∧ j = j' := by
  have dp := debtor_of_t hi h
  have dp' := debtor_of_t hi' h'
  have cn := creditor_of_t hj h
  have cn' := creditor_of_t hj' h'
  rcases Nat.lt_trichotomy i i' with hii | hii | hii
  · have hjj := chain_of_t h h' hii
    have g1 := rankD_gap hi dp hii
    have g2 := rankC_le o hjj
    omega
  · subst hii
    refine ⟨rfl, ?_⟩
    rcases Nat.lt_trichotomy j j' with hjj | hjj | hjj
    · have g := rankC_gap hj cn hjj
      have := rankD_le o (Nat.le_refl i)
      omega
    · exact hjj
    · have g := rankC_gap hj' cn' hjj
      omega
  · have hjj := chain_of_t h' h hii
    have g1 := rankD_gap hi' dp' hii
    have g2 := rankC_le o hjj
    omega

/-- The number of positive pairs, with pair `(i, j)` encoded as `i * n + j`. -/
def transfers (o : List Int) : Nat :=
  ((List.range (o.length * o.length)).filter
    fun k => 0 < t o (k / o.length) (k % o.length)).length

theorem transfers_le (o : List Int) : transfers o ≤ o.length - 1 := by
  unfold transfers
  rcases Nat.eq_zero_or_pos o.length with h0 | hpos
  · simp [h0]
  let L := (List.range (o.length * o.length)).filter
    fun k => 0 < t o (k / o.length) (k % o.length)
  let f : Nat → Nat := fun k => rankD o (k / o.length) + rankC o (k % o.length)
  have hL : L.Nodup := (List.nodup_range).filter _
  have bounds : ∀ k ∈ L, k / o.length < o.length ∧ k % o.length < o.length := by
    intro k hk
    have hk' := (List.mem_filter.mp hk).1
    rw [List.mem_range] at hk'
    exact ⟨Nat.div_lt_of_lt_mul hk', Nat.mod_lt _ hpos⟩
  have pos_of_mem : ∀ k ∈ L, 0 < t o (k / o.length) (k % o.length) := by
    intro k hk
    have := (List.mem_filter.mp hk).2
    simpa using this
  have hinj : ∀ x ∈ L, ∀ y ∈ L, f x = f y → x = y := by
    intro x hx y hy hxy
    have bx := bounds x hx
    have by' := bounds y hy
    obtain ⟨h1, h2⟩ := rank_inj bx.1 by'.1 bx.2 by'.2 (pos_of_mem x hx) (pos_of_mem y hy) hxy
    have ex := Nat.div_add_mod x o.length
    have ey := Nat.div_add_mod y o.length
    rw [← ex, ← ey, h1, h2]
  have hnd : (L.map f).Nodup := by
    unfold List.Nodup
    rw [List.pairwise_map]
    exact hL.imp_of_mem (fun ha hb hne heq => hne (hinj _ ha _ hb heq))
  have hroom : ∀ k ∈ L, f k < o.length - 1 := by
    intro k hk
    have bk := bounds k hk
    have A := pos_of_mem k hk
    have g1 := rankD_gap (i' := o.length) bk.1 (debtor_of_t bk.1 A) bk.1
    have g2 := rankC_gap (j' := o.length) bk.2 (creditor_of_t bk.2 A) bk.2
    have tot := rank_total o
    show rankD o (k / o.length) + rankC o (k % o.length) < o.length - 1
    omega
  have hsub : L.map f ⊆ List.range (o.length - 1) := by
    intro y hy
    obtain ⟨k, hk, rfl⟩ := List.mem_map.mp hy
    exact List.mem_range.mpr (hroom k hk)
  have := hnd.length_le_of_subset hsub
  simpa [List.length_map, List.length_range] using this


/-! ## The generated formula is `t`

`settle_rules` writes, for `from`, `to` in 1..n (0-based `i = from - 1`,
`j = to - 1`): `covered = min(total(from, owes), total(to, owed))` and
`before = max(total(from - 1, owes), total(to - 1, owed))` (for `from = 1` or
`to = 1` only the other term; for `1, 1` no `before`), then the amount
`covered - before` when positive. Here `total(k, owes)` is `D o k` and
`total(k, owed)` is `C o k`. The next lemma checks that this is `t`. -/

/-- The amount as the generator writes it, with `before` taken as `max` of the two
terms (the `from = 1` and `to = 1` cases use one term, which is the same because
`D o 0 = C o 0 = 0` and `D`, `C` are nonnegative). -/
def generatedAmount (o : List Int) (i j : Nat) : Int :=
  let covered := min (D o (i + 1)) (C o (j + 1))
  let overlap := covered - max (D o i) (C o j)
  if 0 < overlap then overlap else 0

theorem generated_is_t (o : List Int) (i j : Nat) : generatedAmount o i j = t o i j := by
  have hD : 0 ≤ D o i := by unfold D; exact P_nonneg _ (pos_nonneg o) i
  have hC : 0 ≤ C o j := by unfold C; exact P_nonneg _ (neg_nonneg o) j
  dsimp only [generatedAmount, t, ov]
  split <;> omega

/-! ## Fixed-width arithmetic does not wrap

`settle` is proven over the integers. The generated i32 code computes the same
numbers when every partial total fits in i32. With at most 21 balances, each in
±100,000,000 (the `need` lines), every partial total lies in [0, 2,100,000,000],
which is below 2^31 - 1 = 2,147,483,647. -/

theorem sum_le_len : ∀ (o : List Int), (∀ x ∈ o, x ≤ 100000000) →
    o.sum ≤ o.length * 100000000
  | [], _ => by simp
  | x :: xs, h => by
    have hx := h x (by simp)
    have := sum_le_len xs (fun y hy => h y (by simp [hy]))
    simp only [List.sum_cons, List.length_cons]
    push_cast
    omega

theorem total_fits_i32 (o : List Int) (hb : ∀ x ∈ o, 0 ≤ x ∧ x ≤ 100000000)
    (hl : o.length ≤ 21) (k : Nat) : 0 ≤ P o k ∧ P o k ≤ 2100000000 := by
  have hw : ∀ w ∈ o, 0 ≤ w := fun w hw => (hb w hw).1
  have hs := sum_le_len o (fun x hx => (hb x hx).2)
  have hle := P_le_sum o hw k
  have hn := P_nonneg o hw k
  have hl' : (o.length : Int) ≤ 21 := by omega
  exact ⟨hn, by omega⟩

/-- The wrapping sum `o_1 +% ... +% o_n == 0` in i32 means the integer sum is 0,
because the integer sum lies strictly inside (-2^32, 2^32). -/
theorem wrapping_sum_zero_iff (s : Int) (hs : -2100000000 ≤ s ∧ s ≤ 2100000000) :
    s % 4294967296 = 0 ↔ s = 0 := by
  omega
