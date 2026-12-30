# @explainer: an animated explanation in plain words

Write one action per line. Layout and timing are automatic: never give pixel positions or times.

    scene "How a leaf makes sugar"
    @explainer
    show circle sun "Sun" at left
    show box leaf "Leaf"
    show badge sugar "Sugar" at right
    narrate "Light reaches the leaf."
    connect sun -> leaf "light"
    together {
      connect leaf -> sugar "builds"
      highlight leaf
    }
    show equation eq "6CO_2 + 6H_2O -> C_6H_{12}O_6 + 6O_2" at bottom

## Lines

| Line | What it does |
| --- | --- |
| `title "words"` | heading over the picture |
| `show KIND id "words" [at ZONE]` | KIND: box, badge, circle, text, equation, arrow |
| `connect a -> b "why"` | arrow between two things; chains work: `a -> b -> c` |
| `highlight a b` | draws the eye to them |
| `morph a "new words"` / `morph a -> b` | changes words / turns one thing into another |
| `hide a` | fades it out |
| `together { ... }` | the lines inside happen at once |
| `narrate "sentence"` | caption under the picture |
| `pause 2` | rest, in seconds |
| `layout row` / `column` / `grid` | how the middle is arranged |

ZONE: top, left, center, right, bottom, title. Say nothing and it goes in the center.
`#` and a space after a line starts a comment.

## 3D (z is up; things in one zone share one view)

    camera yaw 35 pitch 22
    show 3d-axes ax
    show 3d-vector v (2,1,1) "v"
    show 3d-sphere s (0,0,0) r:1
    show 3d-cone c (0,0,0) (0,0,2) r:1
    show 3d-cylinder y (0,0,0) (0,0,2) r:0.5
    show 3d-plane p (0,0,0) normal:(0,0,1) size:2
    show 3d-curve h helix        # or circle, sine, parabola
    show 3d-surface f saddle     # or paraboloid, wave, dome
    show 3d-grid floor

## Good scenes

- Three to eight things. More than that reads better as two scenes.
- Words on a thing are a name, not a sentence. Put sentences in `narrate`.
- Show a thing before you connect it, and highlight what the narration is about.
