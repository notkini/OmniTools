import { Select } from "../../../components/ui/Select";

/** Anchor wire values match Rust `Anchor` (`snake_case` serde names). */
export type Anchor =
  | "top_left"
  | "top_center"
  | "top_right"
  | "center_left"
  | "center"
  | "center_right"
  | "bottom_left"
  | "bottom_center"
  | "bottom_right";

export const ANCHOR_OPTIONS: readonly { value: Anchor; label: string }[] = [
  { value: "top_left", label: "Top left" },
  { value: "top_center", label: "Top center" },
  { value: "top_right", label: "Top right" },
  { value: "center_left", label: "Center left" },
  { value: "center", label: "Center" },
  { value: "center_right", label: "Center right" },
  { value: "bottom_left", label: "Bottom left" },
  { value: "bottom_center", label: "Bottom center" },
  { value: "bottom_right", label: "Bottom right" },
];

interface AnchorSelectProps {
  value: Anchor;
  onChange: (value: Anchor) => void;
  label?: string;
  hint?: string;
}

export function AnchorSelect({
  value,
  onChange,
  label = "Position",
  hint,
}: AnchorSelectProps) {
  return (
    <Select
      label={label}
      value={value}
      options={ANCHOR_OPTIONS}
      onChange={onChange}
      hint={hint}
    />
  );
}
