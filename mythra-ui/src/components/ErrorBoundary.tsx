import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";

interface ErrorBoundaryProps {
  children: ReactNode;
}

interface ErrorBoundaryState {
  error: Error | null;
}

/**
 * Evita tela preta silenciosa em erros de renderização/hooks/rotas lazy.
 * Exibe o erro e oferece recarregar ou voltar para a Home.
 */
export default class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("Mythra: erro fatal de renderização", error, info.componentStack);
  }

  render() {
    const { error } = this.state;
    if (!error) {
      return this.props.children;
    }
    return (
      <div
        role="alert"
        className="fixed inset-0 z-[200] flex items-center justify-center bg-black px-6 text-white"
      >
        <div className="max-w-lg rounded-2xl border border-white/50 bg-[#121212] p-6 text-center">
          <p className="text-[10px] font-semibold uppercase tracking-[0.3em] text-white/55">
            Mythra
          </p>
          <h1 className="mt-2 text-lg font-semibold">Algo deu errado ao abrir esta tela</h1>
          <p className="mt-2 break-words text-xs leading-relaxed text-white/70">
            {error.message || "Erro inesperado na interface."}
          </p>
          <div className="mt-5 flex flex-wrap items-center justify-center gap-2">
            <button
              type="button"
              className="btn-primary min-h-10 px-4 text-xs"
              onClick={() => {
                window.location.hash = "#/";
                this.setState({ error: null });
              }}
            >
              Voltar ao início
            </button>
            <button
              type="button"
              className="btn-secondary min-h-10 px-4 text-xs"
              onClick={() => window.location.reload()}
            >
              Recarregar
            </button>
          </div>
        </div>
      </div>
    );
  }
}
