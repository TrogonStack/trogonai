import { Component, type ReactNode } from 'react';

interface Props {
  source: string;
  children: ReactNode;
}

interface State {
  source: string;
  failed: boolean;
}

// Shows the original text when its Markdown cannot render, such as nesting deeper than the call stack.
// It is a boundary because React can also run out of stack on elements the renderer did return.
export class MarkdownFallback extends Component<Props, State> {
  override state: State = { source: this.props.source, failed: false };

  static getDerivedStateFromProps({ source }: Props, state: State): State | null {
    return source === state.source ? null : { source, failed: false };
  }

  static getDerivedStateFromError(): Partial<State> {
    return { failed: true };
  }

  override render() {
    return this.state.failed ? <pre className="whitespace-pre-wrap">{this.props.source}</pre> : this.props.children;
  }
}
