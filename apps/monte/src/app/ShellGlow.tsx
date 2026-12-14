// Render one still frame per size or theme. Never run a decorative loop
// alongside the market data stream.
import { memo } from "react";
import GradientASCII, { GLOW_COLORS } from "../ds/Backdrop.tsx";

export default memo(function ShellGlow({ light }: { light: boolean }) {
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
      still
      dpr={1}
      mouseInteraction={false}
      clickEffect="none"
      lightMode={light}
    />
  );
});
