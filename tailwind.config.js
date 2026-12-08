/** @type {import('tailwindcss').Config} */
export default {
  darkMode: 'class',
  content: ['./index.html', './src/**/*.{js,ts,jsx,tsx}'],
  theme: {
    extend: {
      colors: {
        /* Semantic surfaces — every value is an HSL triple from src/index.css */
        background: 'hsl(var(--c-bg) / <alpha-value>)',
        foreground: 'hsl(var(--c-text) / <alpha-value>)',
        card: {
          DEFAULT: 'hsl(var(--c-surface) / <alpha-value>)',
          hover: 'hsl(var(--c-surface-hover) / <alpha-value>)',
          foreground: 'hsl(var(--c-text) / <alpha-value>)',
        },
        popover: {
          DEFAULT: 'hsl(var(--c-surface) / <alpha-value>)',
          foreground: 'hsl(var(--c-text) / <alpha-value>)',
        },
        primary: {
          DEFAULT: 'hsl(var(--c-primary) / <alpha-value>)',
          hover: 'hsl(var(--c-primary-hover) / <alpha-value>)',
          active: 'hsl(var(--c-primary-active) / <alpha-value>)',
          soft: 'hsl(var(--c-primary-soft) / <alpha-value>)',
          foreground: 'hsl(var(--c-primary-foreground) / <alpha-value>)',
        },
        secondary: {
          DEFAULT: 'hsl(var(--c-surface-2) / <alpha-value>)',
          hover: 'hsl(var(--c-surface-3) / <alpha-value>)',
          foreground: 'hsl(var(--c-text) / <alpha-value>)',
        },
        muted: {
          DEFAULT: 'hsl(var(--c-surface-2) / <alpha-value>)',
          foreground: 'hsl(var(--c-text-3) / <alpha-value>)',
        },
        accent: {
          DEFAULT: 'hsl(var(--c-accent) / <alpha-value>)',
          foreground: 'hsl(var(--c-primary-foreground) / <alpha-value>)',
        },
        border: 'hsl(var(--c-border) / <alpha-value>)',
        input: 'hsl(var(--c-border-strong) / <alpha-value>)',
        ring: 'hsl(var(--c-primary) / <alpha-value>)',
        success: 'hsl(var(--c-success) / <alpha-value>)',
        warning: 'hsl(var(--c-warning) / <alpha-value>)',
        danger: 'hsl(var(--c-danger) / <alpha-value>)',
        info: 'hsl(var(--c-info) / <alpha-value>)',
        /* Traffic / routing semantics shared by Proxies, Rules, Connections */
        proxy: 'hsl(var(--c-proxy) / <alpha-value>)',
        direct: 'hsl(var(--c-direct) / <alpha-value>)',
        reject: 'hsl(var(--c-reject) / <alpha-value>)',
      },
      fontFamily: {
        sans: [
          'Inter',
          'system-ui',
          '-apple-system',
          'Segoe UI',
          'Roboto',
          'PingFang SC',
          'Hiragino Sans GB',
          'Microsoft YaHei',
          'Noto Sans SC',
          'sans-serif',
        ],
        mono: ['JetBrains Mono', 'SFMono-Regular', 'Consolas', 'Liberation Mono', 'monospace'],
      },
      borderRadius: {
        sm: 'var(--radius-sm)',
        md: 'var(--radius-md)',
        lg: 'var(--radius-lg)',
        xl: 'var(--radius-xl)',
        '2xl': 'calc(var(--radius-xl) + 6px)',
      },
      boxShadow: {
        card: '0 1px 2px 0 hsl(var(--c-shadow) / 0.06), 0 1px 3px 0 hsl(var(--c-shadow) / 0.10)',
        pop: '0 8px 24px -6px hsl(var(--c-shadow) / 0.18), 0 2px 8px -2px hsl(var(--c-shadow) / 0.12)',
        glow: '0 0 0 1px hsl(var(--c-primary) / 0.35), 0 0 18px -2px hsl(var(--c-primary) / 0.45)',
      },
      spacing: {
        sidebar: 'var(--sidebar-w)',
        bottomnav: 'var(--bottom-nav-h)',
      },
      transitionTimingFunction: {
        swift: 'cubic-bezier(0.22, 1, 0.36, 1)',
      },
      keyframes: {
        'fade-in': {
          from: { opacity: '0' },
          to: { opacity: '1' },
        },
        'slide-up': {
          from: { opacity: '0', transform: 'translateY(6px)' },
          to: { opacity: '1', transform: 'translateY(0)' },
        },
        'pulse-soft': {
          '0%, 100%': { opacity: '1' },
          '50%': { opacity: '0.45' },
        },
      },
      animation: {
        'fade-in': 'fade-in 160ms ease-out both',
        'slide-up': 'slide-up 200ms cubic-bezier(0.22, 1, 0.36, 1) both',
        'pulse-soft': 'pulse-soft 1.8s ease-in-out infinite',
      },
    },
  },
  plugins: [],
};
