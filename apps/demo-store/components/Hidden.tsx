/** The fields every Manage form sends: which store, and where to go back. */
export function Hidden({ tenant, back, ...more }: { tenant: string; back: string; [name: string]: string }) {
  return (
    <>
      <input type="hidden" name="tenant" value={tenant} />
      <input type="hidden" name="back" value={back} />
      {Object.entries(more).map(([name, value]) => (
        <input key={name} type="hidden" name={name} value={value} />
      ))}
    </>
  );
}
