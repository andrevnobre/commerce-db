package commercedb

import (
	"context"

	pb "github.com/andrevnobre/commerce-db/sdk/go/commercev1"
)

// TenantSettings are a tenant's limits. A nil field takes the server's
// default.
type TenantSettings struct {
	// MaxAnswers is the most answers the tenant may keep in memory, up to
	// 1,000,000.
	MaxAnswers *uint64
	// MaxAnswerBytes is the most bytes its kept answers may take, up to
	// 2^40. Answers are kept while both limits allow.
	MaxAnswerBytes *uint64
	// MaxWriteRate is its write quota, in operations a second (1 to
	// 1,000,000): an Apply over it fails with ResourceExhausted, an import
	// waits. Nil: no limit.
	MaxWriteRate *uint64
	// MaxStoredBytes is its storage quota (1 to 2^50): at or over it,
	// writes that may add data fail with ResourceExhausted. Nil: no limit.
	MaxStoredBytes *uint64
}

// Tenant is a tenant as the server holds it.
type Tenant struct {
	Name string
	// Suspended tenants' storefront and write calls fail with
	// FailedPrecondition; their data is kept.
	Suspended bool
	// Settings are as given; InEffect has the server's defaults filled in.
	Settings, InEffect TenantSettings
	// ChangedAt is the config version of the tenant's last change.
	ChangedAt uint64
	// ConfigVersion is the server's config version when it answered.
	ConfigVersion uint64
}

// GetTenant reads a tenant's status and settings.
func (c *Conn) GetTenant(ctx context.Context, name string) (*Tenant, error) {
	return c.admin1(ctx, func(ctx context.Context) (*pb.TenantInfo, error) {
		return c.admin.GetTenant(ctx, &pb.GetTenantRequest{Name: name})
	})
}

// SetTenantSettings replaces every setting of a tenant: a nil field goes
// back to the server's default. It applies at once. Sending the settings
// a tenant already has changes nothing, so it is retried like a read.
func (c *Conn) SetTenantSettings(ctx context.Context, name string, settings TenantSettings) (*Tenant, error) {
	request := &pb.SetTenantSettingsRequest{
		Name: name,
		Settings: &pb.TenantSettings{
			MaxAnswers:     settings.MaxAnswers,
			MaxAnswerBytes: settings.MaxAnswerBytes,
			MaxWriteRate:   settings.MaxWriteRate,
			MaxStoredBytes: settings.MaxStoredBytes,
		},
	}
	return c.admin1(ctx, func(ctx context.Context) (*pb.TenantInfo, error) {
		return c.admin.SetTenantSettings(ctx, request)
	})
}

// SuspendTenant refuses a tenant's storefront and write calls, keeping its
// data, until ResumeTenant.
func (c *Conn) SuspendTenant(ctx context.Context, name string) (*Tenant, error) {
	return c.setStatus(ctx, name, pb.TenantStatus_TENANT_STATUS_SUSPENDED)
}

// ResumeTenant serves a suspended tenant again.
func (c *Conn) ResumeTenant(ctx context.Context, name string) (*Tenant, error) {
	return c.setStatus(ctx, name, pb.TenantStatus_TENANT_STATUS_ACTIVE)
}

func (c *Conn) setStatus(ctx context.Context, name string, status pb.TenantStatus) (*Tenant, error) {
	return c.admin1(ctx, func(ctx context.Context) (*pb.TenantInfo, error) {
		return c.admin.SetTenantStatus(ctx, &pb.SetTenantStatusRequest{Name: name, Status: status})
	})
}

// admin1 runs one Admin call with retries; every one that answers a
// TenantInfo is safe to repeat.
func (c *Conn) admin1(ctx context.Context, call func(context.Context) (*pb.TenantInfo, error)) (*Tenant, error) {
	var info *pb.TenantInfo
	err := c.retry(ctx, func(ctx context.Context) error {
		var err error
		info, err = call(ctx)
		return err
	})
	if err != nil {
		return nil, convert(err)
	}
	return tenantOut(info), nil
}

func tenantOut(info *pb.TenantInfo) *Tenant {
	settings := func(s *pb.TenantSettings) TenantSettings {
		return TenantSettings{
			MaxAnswers:     s.MaxAnswers,
			MaxAnswerBytes: s.MaxAnswerBytes,
			MaxWriteRate:   s.MaxWriteRate,
			MaxStoredBytes: s.MaxStoredBytes,
		}
	}
	return &Tenant{
		Name:          info.GetName(),
		Suspended:     info.GetStatus() == pb.TenantStatus_TENANT_STATUS_SUSPENDED,
		Settings:      settings(info.GetSettings()),
		InEffect:      settings(info.GetInEffect()),
		ChangedAt:     info.GetChangedAt(),
		ConfigVersion: info.GetConfigVersion(),
	}
}
