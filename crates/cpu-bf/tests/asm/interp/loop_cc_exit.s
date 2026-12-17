# Conditional jumps at a loop bottom. Loop 1 is left early by `IF CC JUMP` to the next
# instruction (the ccblkfn idiom): taken, it leaves the loop without decrementing the count.
# Loop 2 has a backward conditional jump at its bottom: taken, no loop-back and no decrement; not
# taken, the loop-back runs.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0;
	P0 = 10;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 1;
	CC = R0 == 3;
bot:	IF CC JUMP out;			# R0 = 3 at exit
out:	R1 = LC0;			# 8 left: two loop-backs, then the taken exit
	P0 = 10;
	LSETUP (top2, bot2) LC1 = P0;
top2:	R2 += 1;
	CC = R2 < 3;
bot2:	IF CC JUMP top2;		# taken for R2 = 1, 2; then ten loop-backs: R2 = 12
	R3 = LC1;			# 0
	END
