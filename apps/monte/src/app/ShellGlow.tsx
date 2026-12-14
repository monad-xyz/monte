// A faint glow of characters in the window's top left corner, behind the
// mark and the navigation: the floor of the introduction, kept in the
// console at a whisper. Only the characters carry the colour; the window
// stays its own black between them. Drawn a few times a second, and still with reduced
// motion; it stops whenever the window is hidden.

import GradientASCII from "../features/onboarding/Backdrop.tsx";

/** The glow's colours, from the night of the window to the brand's light. */
export const GLOW_COLORS = ["#07081a", "#23277a", "#5f65d5", "#a4affd"];

export default function ShellGlow({ light }: { light: boolean }) {
  return (
    <GradientASCII
      className="shell__glow"
      aria-hidden="true"
      shape="rise"
      colors={GLOW_COLORS}
      cellSize={9}
      characters=" .:+x"
      grain={0}
      scale={1}
      lift={1.2}
      gradientOpacity={0}
      glyphOpacity={1}
      glow={0.04}
      speed={0.35}
      fps={24}
      mouseInteraction={false}
      clickEffect="none"
      fontFamily={'"Roboto Mono", ui-monospace, monospace'}
      lightMode={light}
    />
  );
}
