# Notes, variant B (pipeline)

- Reference followed most closely: madVR's Ctrl+J OSD (the processing chain listed in order, each step with its cost), plus the frame-time bars of RTSS/Steam's overlay for the restoration cost. Screenshots could not be fetched (two searches and three page fetches returned none), so both come from memory.
- Form carries state: lit node with halo = working; hollow amber ring + dimmed label = off, with a one-phrase italic reason; lit node inside an amber ring = working but stepped down (2x → 1x). Amber is the only accent, used only for exceptions.
- Connector dot spacing is the picture rate (sparse at 23,976, near-solid at 165); after an off stage the connector dims and stays sparse, so where enhancement stops reads from shape.
- Renderer fit: nodes, halo and dots are circles (`Shape::circle`); the cost bars and the budget hairline (one refresh, 6,06 ms) are solid rects; the vignette is one vignette cell (vertical gradient × horizontal mask). No blur, no text outline.
- Only gap, the hollow ring: there is no stroked circle shape. Draw it as a 48×48 icon path (the circle of INFO in `icons.rs`) through `Canvas::icon`, which already takes a colour. Easy; no new primitive.
- Over bright picture the corner vignette alone keeps it readable (checked with the panel moved onto the pavement); the panel is about 900×650 px of 2560×1440.
