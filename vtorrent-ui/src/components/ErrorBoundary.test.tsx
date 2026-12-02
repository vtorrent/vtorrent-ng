// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import ErrorBoundary from './ErrorBoundary'

function Boom(): JSX.Element {
  throw new Error('render exploded')
}

describe('ErrorBoundary', () => {
  afterEach(cleanup)

  it('renders its children when nothing throws', () => {
    render(
      <ErrorBoundary>
        <p>wallet dashboard</p>
      </ErrorBoundary>
    )
    expect(screen.getByText('wallet dashboard')).toBeInTheDocument()
  })

  it('keeps the app on screen instead of unmounting the tree', () => {
    // React logs the caught error; silence it so the test output stays clean.
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>
    )
    expect(screen.getByRole('heading', { name: /something went wrong/i })).toBeInTheDocument()
    expect(screen.getByText(/funds are safe/i)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /reload/i })).toBeInTheDocument()
    spy.mockRestore()
  })

  it('shows the error detail so a report can be specific', () => {
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>
    )
    expect(screen.getByText(/render exploded/)).toBeInTheDocument()
    spy.mockRestore()
  })

  it('reloads the window from the recovery button', () => {
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    const reload = vi.fn()
    const original = window.location
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: { ...original, reload },
    })
    render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>
    )
    fireEvent.click(screen.getByRole('button', { name: /reload/i }))
    expect(reload).toHaveBeenCalled()
    Object.defineProperty(window, 'location', { configurable: true, value: original })
    spy.mockRestore()
  })
})
