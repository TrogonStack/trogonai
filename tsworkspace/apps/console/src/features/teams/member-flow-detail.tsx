import { createContext, useCallback, useContext, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

type Target = { focus: string; node: HTMLDivElement };
const Register = createContext<((target?: Target) => void) | undefined>(undefined);
const Destination = createContext<Target | undefined>(undefined);

// Each panel owns its own authorization lifecycle. Only the graph's destination
// and selected member cross panels. No channel or policy snapshot is cached here.
export function MemberFlowProvider({ children }: { children: ReactNode }) {
  const [target, register] = useState<Target>();
  return (
    <Register value={register}>
      <Destination value={target}>{children}</Destination>
    </Register>
  );
}

export function MemberFlowOutlet({ focus }: { focus: string }) {
  const register = useContext(Register);
  const ref = useCallback(
    (node: HTMLDivElement | null) => {
      register?.(node ? { node, focus } : undefined);
    },
    [register, focus],
  );
  return <div ref={ref} className="grid min-w-0 gap-2 empty:hidden" />;
}

export function MemberFlowDetail({ children }: { children: (focus: string) => ReactNode }) {
  const target = useContext(Destination);
  return target ? createPortal(children(target.focus), target.node) : null;
}
