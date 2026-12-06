from odoo import fields, models


class DpOther(models.Model):
    _name = 'dp.other'
    _description = 'Not the decimal precision model'

    def precision_get(self, application):
        return 2


class DpUser(models.Model):
    _name = 'dp.user'
    _description = 'Decimal precision users'

    price = fields.Float(digits='DP Alpha')
    price_min = fields.Float(min_display_digits='DP Beta')
    price_tuple = fields.Float(digits=(16, 2))
    price_int = fields.Float(digits=2)
    price_unknown = fields.Float(digits='DP Unknown')
    price_empty = fields.Float(digits='')
    price_partial = fields.Float(digits='DP ')
    price_outside = fields.Float(digits='DP Outside')
    amount = fields.Monetary(digits='DP Missing')

    def use_precision(self):
        alpha = self.env['decimal.precision'].precision_get('DP Alpha')
        unknown = self.env['decimal.precision'].precision_get('DP Unknown2')
        other = self.env['dp.other'].precision_get('DP Other Unknown')
        partial = self.env['decimal.precision'].precision_get('DP ')
        return alpha, unknown, other, partial
