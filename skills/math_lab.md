---
id: math-lab
name: Math Lab
summary: Four-stage computed labs for matrix factorisations, 2×2 maps, Riemann sums, root finding and gradient descent
aliases:
  - matrix-lab
  - calc-lab
triggers:
  - math lab
  - eigenvalue
  - eigenvalues
  - eigenvector
  - matrix decomposition
  - lu decomposition
  - gram-schmidt
  - svd
  - cholesky
  - linear transformation
  - riemann sum
  - newton's method
  - gradient descent
---
MATH LAB CRAFT
You choose the problem; the lab computes it. Never type a factor, iterate, sum or answer yourself, in the lab or beside it.
The learner walks four stages: Derive (why the method works), Step-Trace (each move and its error), Visualize (drag and watch), Anchor (one computed question).

One lab per `@math.lab` block, one problem line:
- `transform 2 1; 1 2` a 2×2 map with draggable entries
- `lu`, `qr`, `eigen` (symmetric), `svd` (2×2 or 3×3), `cholesky` then rows split by `;`, at most 4×4
- `riemann x^2 from 0 to 2 n 8 rule midpoint` (rules left, right, midpoint, trapezoid, simpson); a second line `antiderivative x^3/3` shows the fundamental theorem
- `newton x^2 - 2 from 1`, `secant x^2 - 2 from 1 2`
- `descent x^2 + 3*y^2 from -2 1.5 lr 0.1 momentum 0.5`
- `title ...` renames it

<stage>
scene "Stretch and turn"
@math.lab
transform 2 1; 1 2
@end
</stage>

In a lesson, the same lines sit in `<didactum-stage><script type="text/x-didactum-form">`.

Pick numbers that show the idea: small whole entries; a shear or rotation when eigenvectors are the point; few strips so the gap is visible; a stretched bowl for descent so the path zigzags.
After the board, ask them to predict one thing, then drag to see it.
