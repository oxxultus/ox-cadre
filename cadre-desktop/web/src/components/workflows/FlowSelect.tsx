import styles from "./workflows.module.css";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
export function FlowSelect({
  value,
  options,
  onChange,
  label,
}: {
  value: string;
  options: readonly (readonly [string, string])[];
  onChange: (value: string) => void;
  label: string;
}) {
  return (
    <div className={styles.flowSelect}>
      <Select
        value={value}
        onValueChange={(v) => {
          if (v !== null) onChange(v);
        }}
      >
        <SelectTrigger aria-label={label} size="sm">
          <SelectValue>{options.find(([v]) => v === value)?.[1] ?? label}</SelectValue>
        </SelectTrigger>
        <SelectPopup>
          {options.map(([v, name]) => (
            <SelectItem key={v} value={v} label={name}>
              {name}
            </SelectItem>
          ))}
        </SelectPopup>
      </Select>
    </div>
  );
}
