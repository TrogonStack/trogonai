import { createContext, useContext, useState, type ReactNode } from 'react';

interface Notice {
  message: string;
  failed: boolean;
}

const Context = createContext<(message: string, failed?: boolean) => void>(() => undefined);

export const useNotify = () => useContext(Context);

export function NoticeProvider({ children }: { children: ReactNode }) {
  const [notice, setNotice] = useState<Notice>();
  return (
    <Context value={(message, failed = false) => setNotice({ message, failed })}>
      {children}
      <p
        role={notice?.failed ? 'alert' : 'status'}
        className={notice?.failed ? 'text-danger-ink text-[13px]' : 'text-muted-foreground text-[13px]'}
      >
        {notice?.message}
      </p>
    </Context>
  );
}

export const failure = (error: unknown) => (error instanceof Error ? error.message : 'Unexpected failure.');
