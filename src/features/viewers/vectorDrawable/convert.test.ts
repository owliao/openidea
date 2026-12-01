import { describe, expect, it } from "vitest";
import { resolveVectorColor, vectorDrawableToSvg } from "./convert";

describe("vectorDrawableToSvg", () => {
  it("converts Android VectorDrawable XML with groups, paths and @color refs into SVG", () => {
    const xml = `<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="24dp"
    android:height="24dp"
    android:viewportWidth="24"
    android:viewportHeight="24">
    <group android:translateX="2" android:rotation="45">
        <path
            android:fillColor="@color/brand"
            android:fillType="evenOdd"
            android:strokeColor="#80FF0000"
            android:strokeWidth="1.5"
            android:pathData="M12,2L2,22h20L12,2z" />
    </group>
</vector>`;

    const svg = vectorDrawableToSvg(xml, { brand: "#FF6200EE" });
    expect(svg).toBeTruthy();
    expect(svg).toContain('viewBox="0 0 24 24"');
    expect(svg).toContain('transform="translate(2 0) rotate(45)"');
    expect(svg).toContain('fill="#6200EEFF"');
    expect(svg).toContain('stroke="#FF000080"');
    expect(svg).toContain('fill-rule="evenodd"');
  });

  it("returns null for non-vector XML drawables", () => {
    expect(vectorDrawableToSvg('<selector xmlns:android="http://schemas.android.com/apk/res/android"/>')).toBeNull();
    expect(resolveVectorColor("@android:color/transparent")).toBe("none");
  });
});
